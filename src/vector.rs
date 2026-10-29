//! In-memory vector index over the `vecs` table.
//!
//! Vectors are L2-normalized and stored as int8 (4x smaller than f32, with negligible
//! recall loss for ranking). Search is exact: a full int8 dot-product scan. Above
//! [`PREFILTER_ABOVE`] rows, a sign-bit Hamming pass first narrows the field to the best
//! candidates, then int8 rescoring ranks those, which keeps large graphs fast.
//! The index loads lazily and then picks up new rows incrementally by `seq`.

use crate::db::Result;
use rusqlite::Connection;
use std::collections::HashMap;

const PREFILTER_ABOVE: usize = 20_000;

/// Normalize and quantize to int8. Returns (values, scale) where value ≈ x * scale.
pub fn quantize(v: &[f32]) -> (Vec<i8>, f32) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm == 0.0 {
        return (vec![0; v.len()], 1.0);
    }
    let max = v
        .iter()
        .map(|x| (x / norm).abs())
        .fold(0f32, f32::max)
        .max(1e-9);
    let scale = 127.0 / max;
    let q = v
        .iter()
        .map(|x| ((x / norm) * scale).round().clamp(-127.0, 127.0) as i8)
        .collect();
    (q, scale)
}

#[inline]
fn dot_i8(a: &[i8], b: &[i8]) -> i32 {
    // Written so LLVM vectorizes it (widening multiply-add).
    a.iter().zip(b).map(|(x, y)| *x as i32 * *y as i32).sum()
}

fn sign_bits(v: &[i8]) -> Vec<u64> {
    let mut out = vec![0u64; v.len().div_ceil(64)];
    for (i, x) in v.iter().enumerate() {
        if *x > 0 {
            out[i / 64] |= 1 << (i % 64);
        }
    }
    out
}

pub struct VecIndex {
    dim: usize,
    words: usize,
    ids: Vec<i64>,
    data: Vec<i8>,
    inv_scale: Vec<f32>,
    bits: Vec<u64>,
    alive: Vec<bool>,
    pos: HashMap<i64, usize>,
    live: usize,
    last_seq: i64,
}

impl VecIndex {
    fn empty(dim: usize) -> Self {
        Self {
            dim,
            words: dim.div_ceil(64),
            ids: vec![],
            data: vec![],
            inv_scale: vec![],
            bits: vec![],
            alive: vec![],
            pos: HashMap::new(),
            live: 0,
            last_seq: 0,
        }
    }

    /// Load everything, or `None` when no vectors are stored yet.
    pub fn load(conn: &Connection) -> Result<Option<Self>> {
        let dim: Option<i64> = conn
            .query_row(
                "SELECT length(data) FROM vecs ORDER BY seq DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .ok();
        let Some(dim) = dim.filter(|d| *d > 0) else {
            return Ok(None);
        };
        let mut idx = Self::empty(dim as usize);
        idx.refresh(conn)?;
        Ok(Some(idx))
    }

    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Pull rows written since the last load (by this or another process).
    /// Returns false when the stored dimension changed and the index must be rebuilt.
    pub fn refresh(&mut self, conn: &Connection) -> Result<bool> {
        let max_seq: i64 =
            conn.query_row("SELECT coalesce(max(seq), 0) FROM vecs", [], |r| r.get(0))?;
        if max_seq <= self.last_seq {
            return Ok(true);
        }
        let mut stmt =
            conn.prepare_cached("SELECT rowid, data, scale, seq FROM vecs WHERE seq > ?1")?;
        let mut rows = stmt.query([self.last_seq])?;
        while let Some(r) = rows.next()? {
            let rowid: i64 = r.get(0)?;
            let bytes: Vec<u8> = r.get(1)?;
            if bytes.len() != self.dim {
                return Ok(false);
            }
            let q: Vec<i8> = bytes.iter().map(|b| *b as i8).collect();
            self.upsert(rowid, &q, r.get(2)?);
        }
        self.last_seq = max_seq;
        Ok(true)
    }

    pub fn upsert(&mut self, rowid: i64, q: &[i8], scale: f32) {
        let bits = sign_bits(q);
        if let Some(&p) = self.pos.get(&rowid) {
            self.data[p * self.dim..(p + 1) * self.dim].copy_from_slice(q);
            self.bits[p * self.words..(p + 1) * self.words].copy_from_slice(&bits);
            self.inv_scale[p] = 1.0 / scale;
            if !self.alive[p] {
                self.alive[p] = true;
                self.live += 1;
            }
            return;
        }
        self.pos.insert(rowid, self.ids.len());
        self.ids.push(rowid);
        self.data.extend_from_slice(q);
        self.bits.extend_from_slice(&bits);
        self.inv_scale.push(1.0 / scale);
        self.alive.push(true);
        self.live += 1;
    }

    pub fn remove(&mut self, rowid: i64) {
        if let Some(&p) = self.pos.get(&rowid)
            && self.alive[p]
        {
            self.alive[p] = false;
            self.live -= 1;
        }
    }

    /// Top-k rows by cosine similarity, restricted to rows `allow` accepts.
    pub fn search(
        &self,
        query: &[f32],
        k: usize,
        allow: Option<&dyn Fn(i64) -> bool>,
    ) -> Vec<(i64, f32)> {
        if query.len() != self.dim || self.live == 0 || k == 0 {
            return vec![];
        }
        let (q, qs) = quantize(query);
        let inv_q = 1.0 / qs;
        let ok = |p: usize| self.alive[p] && allow.is_none_or(|f| f(self.ids[p]));

        let candidates: Vec<usize> = if self.live > PREFILTER_ABOVE {
            let qb = sign_bits(&q);
            let mut ham: Vec<(u32, usize)> = (0..self.ids.len())
                .filter(|&p| ok(p))
                .map(|p| {
                    let row = &self.bits[p * self.words..(p + 1) * self.words];
                    (
                        row.iter().zip(&qb).map(|(a, b)| (a ^ b).count_ones()).sum(),
                        p,
                    )
                })
                .collect();
            let keep = (k * 16).max(1000).min(ham.len());
            if keep < ham.len() {
                ham.select_nth_unstable(keep);
                ham.truncate(keep);
            }
            ham.into_iter().map(|(_, p)| p).collect()
        } else {
            (0..self.ids.len()).filter(|&p| ok(p)).collect()
        };

        let mut scored: Vec<(f32, usize)> = candidates
            .into_iter()
            .map(|p| {
                let row = &self.data[p * self.dim..(p + 1) * self.dim];
                (dot_i8(&q, row) as f32 * inv_q * self.inv_scale[p], p)
            })
            .collect();
        let k = k.min(scored.len());
        if k < scored.len() {
            scored.select_nth_unstable_by(k, |a, b| b.0.total_cmp(&a.0));
            scored.truncate(k);
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        scored.into_iter().map(|(s, p)| (self.ids[p], s)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantized_cosine_is_close_to_exact() {
        let a: Vec<f32> = (0..256)
            .map(|i| ((i * 37 % 101) as f32 - 50.0) / 50.0)
            .collect();
        let b: Vec<f32> = (0..256)
            .map(|i| ((i * 53 % 97) as f32 - 48.0) / 48.0)
            .collect();
        let exact = {
            let na = a.iter().map(|x| x * x).sum::<f32>().sqrt();
            let nb = b.iter().map(|x| x * x).sum::<f32>().sqrt();
            a.iter().zip(&b).map(|(x, y)| x * y).sum::<f32>() / (na * nb)
        };
        let (qa, sa) = quantize(&a);
        let (qb, sb) = quantize(&b);
        let approx = dot_i8(&qa, &qb) as f32 / (sa * sb);
        assert!((exact - approx).abs() < 0.01, "{exact} vs {approx}");
    }

    #[test]
    fn search_ranks_and_filters_including_prefilter_path() {
        let dim = 64;
        let mut idx = VecIndex::empty(dim);
        let n = PREFILTER_ABOVE + 500; // exercise the Hamming prefilter
        let mut target = vec![0f32; dim];
        let mut seed: u64 = 0x9e3779b97f4a7c15;
        for i in 0..n {
            let v: Vec<f32> = (0..dim)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed % 2001) as f32 / 1000.0 - 1.0
                })
                .collect();
            if i == 777 {
                target = v.clone();
            }
            let (q, s) = quantize(&v);
            idx.upsert(i as i64, &q, s);
        }
        let hits = idx.search(&target, 5, None);
        assert_eq!(hits[0].0, 777);
        assert!(hits[0].1 > 0.99);
        let odd_only = |r: i64| r % 2 == 1;
        let filtered = idx.search(&target, 5, Some(&odd_only));
        assert!(filtered.iter().all(|(r, _)| r % 2 == 1));
        idx.remove(777);
        assert_ne!(idx.search(&target, 1, None)[0].0, 777);
    }
}
