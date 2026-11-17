# /// script
# requires-python = ">=3.11"
# dependencies = ["temporalio>=1.8"]
# ///
"""Temporal worker that re-embeds a cairn graph with a new model.

Follows the kazekit backfill framework (Notion: "Kazekit Backfill Framework"):
keyset-paginated batches over the primary key, each batch an idempotent, retried
activity, the cursor carried in workflow history and through continue-as-new, a
pause between batches, and progress in a `backfill_status` row. The live vectors
keep serving until the `cutover` signal swaps the new ones in.

The activities call `cairn backfill ...` (src/migrate.rs), so the SQL lives in one place.

  uv run worker.py                      # run the worker
  uv run worker.py start <db> <model>   # start a migration
  uv run worker.py status <db>          # progress
  uv run worker.py cutover <db>         # swap in the new vectors

Before `cutover`, point cairn at the new model (CAIRN_EMBED / CAIRN_EMBED_MODEL, e.g. in
~/.config/cairn/env) and stop the running daemon: a process still on the old model
would see the new `embed_model` and drop every vector. Cancel a running backfill with
`UPDATE backfill_status SET status = 5 WHERE name = '<name>'`.
"""

from __future__ import annotations

import asyncio
import json
import os
import sys
from dataclasses import dataclass
from datetime import timedelta

from temporalio import activity, workflow
from temporalio.client import Client
from temporalio.common import RetryPolicy
from temporalio.exceptions import ActivityError
from temporalio.worker import Worker

TASK_QUEUE = "cairn-embed-backfill"
CAIRN = os.environ.get("CAIRN_BIN", "cairn")


@dataclass
class Args:
    db: str
    name: str
    model: str
    cursor: int = 0
    batch_size: int = 64
    pause_seconds: float = 1.0


async def cairn(db: str, *argv: str) -> dict:
    proc = await asyncio.create_subprocess_exec(
        CAIRN, "backfill", *argv,
        env={**os.environ, "CAIRN_DB": db},
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE,
    )
    out, err = await proc.communicate()
    if proc.returncode != 0:
        raise RuntimeError(err.decode().strip() or f"cairn backfill {argv[0]} failed")
    return json.loads(out)


@activity.defn
async def enqueue(a: Args) -> dict:
    return await cairn(a.db, "enqueue", a.name, a.model)


@activity.defn
async def run_batch(a: Args) -> dict:
    return await cairn(a.db, "batch", a.name, a.model, str(a.cursor), str(a.batch_size))


@activity.defn
async def mark_failed(a: Args) -> dict:
    return await cairn(a.db, "fail", a.name, "batch failed after retries")


@activity.defn
async def cutover(a: Args) -> dict:
    return await cairn(a.db, "cutover", a.name)


@workflow.defn
class EmbedBackfill:
    def __init__(self) -> None:
        self.cutover_requested = False
        self.state = "backfilling"

    @workflow.signal
    def cutover(self) -> None:
        self.cutover_requested = True

    @workflow.query
    def phase(self) -> str:
        return self.state

    @workflow.run
    async def run(self, a: Args) -> dict:
        opts = dict(start_to_close_timeout=timedelta(minutes=10),
                    retry_policy=RetryPolicy(maximum_attempts=5))
        if a.cursor == 0:
            await workflow.execute_activity(enqueue, a, **opts)
        while True:
            try:
                b = await workflow.execute_activity(run_batch, a, **opts)
            except ActivityError:
                await workflow.execute_activity(mark_failed, a, start_to_close_timeout=timedelta(minutes=1))
                raise
            if b["cancelled"]:
                return {"cancelled": True}
            a.cursor = b["next_cursor"]
            if b["done"]:
                break
            if workflow.info().is_continue_as_new_suggested():
                workflow.continue_as_new(a)
            await workflow.sleep(timedelta(seconds=a.pause_seconds))
        self.state = "waiting for cutover signal"
        await workflow.wait_condition(lambda: self.cutover_requested)
        self.state = "cutting over"
        r = await workflow.execute_activity(cutover, a, **opts)
        self.state = "done"
        return r


def workflow_id(db: str) -> str:
    return "cairn-embed-backfill:" + os.path.abspath(db)


async def main() -> None:
    client = await Client.connect(os.environ.get("TEMPORAL_ADDRESS", "localhost:7233"))
    cmd = sys.argv[1] if len(sys.argv) > 1 else "worker"
    if cmd == "worker":
        await Worker(client, task_queue=TASK_QUEUE, workflows=[EmbedBackfill],
                     activities=[enqueue, run_batch, mark_failed, cutover]).run()
    elif cmd == "start":
        db, model = os.path.abspath(sys.argv[2]), sys.argv[3]
        name = sys.argv[4] if len(sys.argv) > 4 else "embed:" + model
        h = await client.start_workflow(EmbedBackfill.run, Args(db, name, model),
                                        id=workflow_id(db), task_queue=TASK_QUEUE)
        print("started", h.id)
    elif cmd == "status":
        h = client.get_workflow_handle(workflow_id(sys.argv[2]))
        print(await h.query(EmbedBackfill.phase))
    elif cmd == "cutover":
        await client.get_workflow_handle(workflow_id(sys.argv[2])).signal(EmbedBackfill.cutover)
        print("cutover requested")


if __name__ == "__main__":
    asyncio.run(main())
