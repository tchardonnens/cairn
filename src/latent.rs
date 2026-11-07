//! A 2D map of the embedding space: each entity's vector projected onto the two
//! directions of largest variance (PCA), for the UI's Latent tab.

use crate::db::Result;
use crate::store::Store;
use serde_json::{Value, json};

/// Every embedding in the store, projected to 2D: one point per entity and one per
/// current fact (`kind` tells them apart). `only` restricts to those entity ids and
/// their facts.
pub fn latent(store: &Store, only: Option<&[String]>) -> Result<Value> {
    // Embeddings are keyed by FTS rowid: node rowid * 2, observation id * 2 + 1 (see store.rs).
    let mut stmt = store.conn.prepare_cached(
        "SELECT n.id, n.name, lower(n.type), 'entity', NULL, v.data, v.scale
           FROM nodes n JOIN vecs v ON v.rowid = n.rowid * 2
         UNION ALL
         SELECT n.id, o.text, lower(n.type), 'fact', o.id, v.data, v.scale
           FROM observations o JOIN nodes n ON n.id = o.node_id JOIN vecs v ON v.rowid = o.id * 2 + 1
          WHERE o.valid_to IS NULL",
    )?;
    let keep: Option<std::collections::HashSet<&str>> =
        only.map(|ids| ids.iter().map(String::as_str).collect());
    let mut meta = Vec::new();
    let mut rows: Vec<Vec<f32>> = Vec::new();
    for r in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<i64>>(4)?,
            r.get::<_, Vec<u8>>(5)?,
            r.get::<_, f64>(6)?,
        ))
    })? {
        let (id, name, kind, what, fact, data, scale) = r?;
        if keep.as_ref().is_some_and(|k| !k.contains(id.as_str())) {
            continue;
        }
        // Rows from an older model can have another length; skip them.
        if rows.first().is_some_and(|f| f.len() != data.len()) {
            continue;
        }
        rows.push(
            data.iter()
                .map(|b| *b as i8 as f32 / scale as f32)
                .collect(),
        );
        meta.push((id, name, kind, what, fact));
    }
    let (xy, explained) = project(&rows);
    let points: Vec<Value> = meta
        .into_iter()
        .zip(xy)
        .map(|((id, name, kind, what, fact), (x, y))| {
            let mut p = json!({"id": id, "name": name, "type": kind, "kind": what, "x": x, "y": y});
            if let Some(f) = fact {
                p["fact"] = json!(f);
            }
            p
        })
        .collect();
    Ok(json!({
        "model": crate::db::meta_get(&store.conn, "embed_model"),
        "explained": explained,
        "points": points,
    }))
}

/// PCA to 2D by power iteration on the centered rows. Returns coordinates scaled to
/// [-1, 1] on the wider axis, and the share of variance each axis explains.
fn project(rows: &[Vec<f32>]) -> (Vec<(f32, f32)>, [f32; 2]) {
    let n = rows.len();
    if n == 0 {
        return (vec![], [0.0; 2]);
    }
    let d = rows[0].len();
    let mut mean = vec![0f32; d];
    for r in rows {
        for (m, x) in mean.iter_mut().zip(r) {
            *m += x / n as f32;
        }
    }
    let c: Vec<Vec<f32>> = rows
        .iter()
        .map(|r| r.iter().zip(&mean).map(|(x, m)| x - m).collect())
        .collect();
    let total: f32 = c.iter().flatten().map(|x| x * x).sum::<f32>().max(1e-12);
    let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
    let mut axes: Vec<Vec<f32>> = Vec::new();
    let mut explained = [0f32; 2];
    for (k, share) in explained.iter_mut().enumerate() {
        // Deterministic start, different per axis.
        let mut v: Vec<f32> = (0..d)
            .map(|i| ((i * 7 + k * 13) % 11) as f32 - 5.0)
            .collect();
        let mut lambda = 0.0;
        for _ in 0..100 {
            // v <- C^T C v, kept orthogonal to earlier axes.
            let proj: Vec<f32> = c.iter().map(|r| dot(r, &v)).collect();
            let mut w = vec![0f32; d];
            for (r, p) in c.iter().zip(&proj) {
                for (wi, ri) in w.iter_mut().zip(r) {
                    *wi += ri * p;
                }
            }
            for a in &axes {
                let t = dot(&w, a);
                for (wi, ai) in w.iter_mut().zip(a) {
                    *wi -= t * ai;
                }
            }
            let norm = dot(&w, &w).sqrt();
            if norm < 1e-12 {
                break;
            }
            lambda = norm;
            v = w.into_iter().map(|x| x / norm).collect();
        }
        *share = lambda / total;
        axes.push(v);
    }
    let xy: Vec<(f32, f32)> = c
        .iter()
        .map(|r| (dot(r, &axes[0]), dot(r, &axes[1])))
        .collect();
    let span = xy
        .iter()
        .map(|(x, y)| x.abs().max(y.abs()))
        .fold(0f32, f32::max)
        .max(1e-9);
    (
        xy.into_iter().map(|(x, y)| (x / span, y / span)).collect(),
        explained,
    )
}

#[cfg(test)]
mod tests {
    use super::project;

    #[test]
    fn finds_the_direction_of_most_variance() {
        // Points spread along (1, 1, 0) with a little noise along z.
        let rows: Vec<Vec<f32>> = (0..20)
            .map(|i| {
                let t = i as f32 - 10.0;
                vec![t, t, if i % 2 == 0 { 0.1 } else { -0.1 }]
            })
            .collect();
        let (xy, explained) = project(&rows);
        assert!(explained[0] > 0.99, "{explained:?}");
        // The first axis orders the points; the second barely moves them.
        let xs: Vec<f32> = xy.iter().map(|p| p.0.abs()).collect();
        assert!((xs[0] - 1.0).abs() < 1e-3 && xs[10] < 0.06, "{xy:?}");
        assert!(xy.iter().all(|p| p.1.abs() < 0.05), "{xy:?}");
        assert_eq!(project(&[]).0.len(), 0);
    }
}
