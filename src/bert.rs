//! BERT sentence encoders (bge) run in-process: tokenize, a post-LayerNorm encoder,
//! the CLS token as the sentence vector, L2-normalized.

use crate::db::Result;
use crate::embed::Embedder;
use ndarray::linalg::general_mat_mul;
use ndarray::{Array1, Array2, ArrayView2, ArrayViewMut2, Axis, concatenate, s};
use safetensors::SafeTensors;
use std::path::Path;
use tokenizers::{Tokenizer, TruncationParams};

const BGE_QUERY: &str = "Represent this sentence for searching relevant passages: ";

/// Instruction a model was trained to see before search queries, keyed by model name
/// (the repo's or folder's last path component). Unlisted models get none.
const QUERY_PREFIXES: &[(&str, &str)] = &[
    ("bge-small-en-v1.5", BGE_QUERY),
    ("bge-base-en-v1.5", BGE_QUERY),
    ("bge-large-en-v1.5", BGE_QUERY),
];

#[derive(serde::Deserialize)]
struct Config {
    hidden_size: usize,
    num_attention_heads: usize,
    num_hidden_layers: usize,
    layer_norm_eps: f32,
    max_position_embeddings: usize,
    hidden_act: String,
}

/// `x·w + b`, with `w` stored as `[in, out]`.
struct Linear {
    w: Array2<f32>,
    b: Array1<f32>,
}

impl Linear {
    fn forward_into(&self, x: ArrayView2<f32>, out: &mut Array2<f32>) {
        matmul_into(x, self.w.view(), out.view_mut());
        *out += &self.b;
    }
}

/// `out = a·b`. On macOS this goes through Accelerate's sgemm, which is much faster
/// than ndarray's portable kernel; elsewhere, and for layouts sgemm can't read, ndarray.
fn matmul_into(a: ArrayView2<f32>, b: ArrayView2<f32>, mut out: ArrayViewMut2<f32>) {
    #[cfg(target_os = "macos")]
    if accelerate::sgemm(&a, &b, &mut out) {
        return;
    }
    general_mat_mul(1.0, &a, &b, 0.0, &mut out);
}

#[cfg(target_os = "macos")]
mod accelerate {
    use ndarray::{ArrayView2, ArrayViewMut2};

    const ROW_MAJOR: i32 = 101;
    const NO_TRANS: i32 = 111;
    const TRANS: i32 = 112;

    #[link(name = "Accelerate", kind = "framework")]
    unsafe extern "C" {
        fn cblas_sgemm(
            order: i32,
            trans_a: i32,
            trans_b: i32,
            m: i32,
            n: i32,
            k: i32,
            alpha: f32,
            a: *const f32,
            lda: i32,
            b: *const f32,
            ldb: i32,
            beta: f32,
            c: *mut f32,
            ldc: i32,
        );
    }

    /// How sgemm reads a `rows × cols` view in row-major order: whether it is
    /// transposed, and its leading dimension. `None` for any other layout.
    fn layout(rows: usize, cols: usize, strides: &[isize]) -> Option<(i32, i32)> {
        match *strides {
            [s0, 1] if s0 >= cols.max(1) as isize => Some((NO_TRANS, i32::try_from(s0).ok()?)),
            [1, s1] if s1 >= rows.max(1) as isize => Some((TRANS, i32::try_from(s1).ok()?)),
            _ => None,
        }
    }

    /// `out = a·b`, or `false` when a view's layout isn't one sgemm can read.
    pub fn sgemm(a: &ArrayView2<f32>, b: &ArrayView2<f32>, out: &mut ArrayViewMut2<f32>) -> bool {
        let ((m, k), (k_b, n)) = (a.dim(), b.dim());
        assert!(k == k_b && out.dim() == (m, n), "matmul shapes");
        let (Some((ta, lda)), Some((tb, ldb)), Some((NO_TRANS, ldc))) = (
            layout(m, k, a.strides()),
            layout(k, n, b.strides()),
            layout(m, n, out.strides()),
        ) else {
            return false;
        };
        let (Ok(m), Ok(n), Ok(k)) = (i32::try_from(m), i32::try_from(n), i32::try_from(k)) else {
            return false;
        };
        if m == 0 || n == 0 || k == 0 {
            return false;
        }
        // SAFETY: shapes agree, and each pointer with its leading dimension spans only its view.
        unsafe {
            cblas_sgemm(
                ROW_MAJOR,
                ta,
                tb,
                m,
                n,
                k,
                1.0,
                a.as_ptr(),
                lda,
                b.as_ptr(),
                ldb,
                0.0,
                out.as_mut_ptr(),
                ldc,
            )
        };
        true
    }
}

/// Most tokens run through one forward pass. A batch's texts share every matrix
/// multiply; the cap bounds the activations (about 30 MB at bge-small's widths).
const MAX_BATCH_TOKENS: usize = 4096;

struct LayerNorm {
    gamma: Array1<f32>,
    beta: Array1<f32>,
    eps: f32,
}

impl LayerNorm {
    fn apply(&self, x: &mut Array2<f32>) {
        let n = x.ncols() as f32;
        for mut row in x.rows_mut() {
            let mean = row.sum() / n;
            let var = row.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / n;
            let inv = 1.0 / (var + self.eps).sqrt();
            row.zip_mut_with(&self.gamma, |v, g| *v = (*v - mean) * inv * g);
            row += &self.beta;
        }
    }
}

struct Embeddings {
    word: Array2<f32>,
    position: Array2<f32>,
    /// Row 0 of the token-type table: every token of a single sentence has type 0.
    token_type: Array1<f32>,
    norm: LayerNorm,
}

struct Layer {
    /// Query, key and value projections side by side: `[hidden, 3·hidden]`.
    qkv: Linear,
    attn_out: Linear,
    attn_norm: LayerNorm,
    up: Linear,
    down: Linear,
    out_norm: LayerNorm,
}

struct Weights {
    embeddings: Embeddings,
    layers: Vec<Layer>,
    heads: usize,
}

pub struct Bert {
    id: String,
    tokenizer: Tokenizer,
    weights: Weights,
    query_prefix: &'static str,
}

impl Bert {
    /// Load from a local folder or a Hugging Face repo id.
    pub fn load(repo_or_path: &str) -> Result<Self> {
        let dir = crate::hub::model_dir(repo_or_path)?;
        let err = |e: &dyn std::fmt::Display| format!("loading BERT model `{repo_or_path}`: {e}");
        let config: Config = serde_json::from_slice(&std::fs::read(dir.join("config.json"))?)
            .map_err(|e| err(&e))?;
        if config.hidden_act != "gelu" {
            return Err(err(&format!("unsupported activation `{}`", config.hidden_act)).into());
        }
        let mut tokenizer =
            Tokenizer::from_file(dir.join("tokenizer.json")).map_err(|e| err(&e))?;
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: config.max_position_embeddings,
                ..Default::default()
            }))
            .map_err(|e| err(&e))?;
        tokenizer.with_padding(None);
        let weights = load_weights(&dir, &config).map_err(|e| err(&e))?;
        let name = repo_or_path.trim_end_matches('/').rsplit('/').next();
        let query_prefix = QUERY_PREFIXES
            .iter()
            .find(|(m, _)| Some(*m) == name)
            .map_or("", |(_, p)| p);
        Ok(Self {
            id: format!("bert:{repo_or_path}"),
            tokenizer,
            weights,
            query_prefix,
        })
    }

    /// Embed several token sequences in one pass. They are packed row after row, not
    /// padded: every projection runs once over all of them, and attention stays
    /// within each sequence's rows, so a text's vector doesn't depend on its batch.
    fn forward(&self, seqs: &[Vec<u32>]) -> Vec<Vec<f32>> {
        let w = &self.weights;
        let e = &w.embeddings;
        let hidden = e.word.ncols();
        let mut starts = Vec::with_capacity(seqs.len());
        let mut total = 0;
        for seq in seqs {
            starts.push(total);
            total += seq.len();
        }
        let mut x = Array2::zeros((total, hidden));
        for (seq, &r0) in seqs.iter().zip(&starts) {
            for (p, &id) in seq.iter().enumerate() {
                let mut row = x.row_mut(r0 + p);
                row.assign(&e.word.row(id as usize));
                row += &e.position.row(p);
                row += &e.token_type;
            }
        }
        e.norm.apply(&mut x);
        let dh = hidden / w.heads;
        let scale = 1.0 / (dh as f32).sqrt();
        let mut qkv = Array2::zeros((total, 3 * hidden));
        let mut ctx = Array2::zeros((total, hidden));
        let mut a = Array2::zeros((total, hidden));
        let mut up = Array2::zeros((total, w.layers[0].up.w.ncols()));
        for l in &w.layers {
            l.qkv.forward_into(x.view(), &mut qkv);
            for (seq, &r0) in seqs.iter().zip(&starts) {
                let rows = r0..r0 + seq.len();
                let mut scores = Array2::zeros((seq.len(), seq.len()));
                for c in (0..hidden).step_by(dh) {
                    let q = qkv.slice(s![rows.clone(), c..c + dh]);
                    let k = qkv.slice(s![rows.clone(), hidden + c..hidden + c + dh]);
                    let v = qkv.slice(s![rows.clone(), 2 * hidden + c..2 * hidden + c + dh]);
                    matmul_into(q, k.t(), scores.view_mut());
                    for mut row in scores.rows_mut() {
                        let max = row.fold(f32::NEG_INFINITY, |m, v| m.max(*v));
                        row.mapv_inplace(|v| ((v - max) * scale).exp());
                        let sum = row.sum();
                        row /= sum;
                    }
                    matmul_into(scores.view(), v, ctx.slice_mut(s![rows.clone(), c..c + dh]));
                }
            }
            l.attn_out.forward_into(ctx.view(), &mut a);
            a += &x;
            l.attn_norm.apply(&mut a);
            l.up.forward_into(a.view(), &mut up);
            up.mapv_inplace(gelu);
            l.down.forward_into(up.view(), &mut x);
            x += &a;
            l.out_norm.apply(&mut x);
        }
        starts
            .iter()
            .map(|&r0| {
                let cls = x.row(r0);
                let norm = cls.dot(&cls).sqrt().max(f32::MIN_POSITIVE);
                cls.iter().map(|v| v / norm).collect()
            })
            .collect()
    }
}

impl Embedder for Bert {
    fn id(&self) -> &str {
        &self.id
    }
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let mut out = Vec::with_capacity(texts.len());
        let mut batch: Vec<Vec<u32>> = Vec::new();
        let mut tokens = 0;
        for t in texts {
            let ids = self
                .tokenizer
                .encode(t.as_str(), true)
                .map_err(|e| format!("tokenizing: {e}"))?
                .get_ids()
                .to_vec();
            if !batch.is_empty() && tokens + ids.len() > MAX_BATCH_TOKENS {
                out.extend(self.forward(&batch));
                batch.clear();
                tokens = 0;
            }
            tokens += ids.len();
            batch.push(ids);
        }
        if !batch.is_empty() {
            out.extend(self.forward(&batch));
        }
        Ok(out)
    }
    fn embed_query(&self, query: &str) -> Result<Vec<f32>> {
        Ok(self
            .embed(&[format!("{}{query}", self.query_prefix)])?
            .pop()
            .unwrap_or_default())
    }
}

/// GELU, erf form. std has no erf, so this uses Abramowitz & Stegun 7.1.26
/// (absolute error ≤ 1.5e-7).
fn gelu(x: f32) -> f32 {
    let z = x.abs() / std::f32::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let poly = t
        * (0.254_829_6
            + t * (-0.284_496_74 + t * (1.421_413_8 + t * (-1.453_152_1 + t * 1.061_405_4))));
    let erf = (1.0 - poly * (-z * z).exp()).copysign(x);
    0.5 * x * (1.0 + erf)
}

fn load_weights(dir: &Path, c: &Config) -> Result<Weights> {
    let bytes = std::fs::read(dir.join("model.safetensors"))?;
    let st = SafeTensors::deserialize(&bytes)?;
    let tensor = |name: &str| -> Result<(Vec<usize>, Vec<f32>)> {
        let t = st.tensor(name).map_err(|e| format!("{name}: {e}"))?;
        if t.dtype() != safetensors::Dtype::F32 {
            return Err(format!("{name}: expected F32, found {:?}", t.dtype()).into());
        }
        let data = t
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        Ok((t.shape().to_vec(), data))
    };
    let matrix = |name: &str| -> Result<Array2<f32>> {
        let (shape, data) = tensor(name)?;
        let [rows, cols] = shape[..] else {
            return Err(format!("{name}: expected a matrix, found shape {shape:?}").into());
        };
        Ok(Array2::from_shape_vec((rows, cols), data)?)
    };
    let vector = |name: &str| -> Result<Array1<f32>> { Ok(Array1::from(tensor(name)?.1)) };
    let linear = |p: &str| -> Result<Linear> {
        Ok(Linear {
            w: matrix(&format!("{p}.weight"))?
                .reversed_axes()
                .as_standard_layout()
                .into_owned(),
            b: vector(&format!("{p}.bias"))?,
        })
    };
    let norm = |p: &str| -> Result<LayerNorm> {
        Ok(LayerNorm {
            gamma: vector(&format!("{p}.weight"))?,
            beta: vector(&format!("{p}.bias"))?,
            eps: c.layer_norm_eps,
        })
    };
    let embeddings = Embeddings {
        word: matrix("embeddings.word_embeddings.weight")?,
        position: matrix("embeddings.position_embeddings.weight")?,
        token_type: matrix("embeddings.token_type_embeddings.weight")?
            .row(0)
            .to_owned(),
        norm: norm("embeddings.LayerNorm")?,
    };
    if embeddings.word.ncols() != c.hidden_size
        || !c.hidden_size.is_multiple_of(c.num_attention_heads)
    {
        return Err("config.json does not match the weights".into());
    }
    let layers = (0..c.num_hidden_layers)
        .map(|i| {
            let p = format!("encoder.layer.{i}");
            Ok(Layer {
                qkv: {
                    let [q, k, v] = ["query", "key", "value"]
                        .map(|n| linear(&format!("{p}.attention.self.{n}")));
                    let (q, k, v) = (q?, k?, v?);
                    Linear {
                        w: concatenate(Axis(1), &[q.w.view(), k.w.view(), v.w.view()])?,
                        b: concatenate(Axis(0), &[q.b.view(), k.b.view(), v.b.view()])?,
                    }
                },
                attn_out: linear(&format!("{p}.attention.output.dense"))?,
                attn_norm: norm(&format!("{p}.attention.output.LayerNorm"))?,
                up: linear(&format!("{p}.intermediate.dense"))?,
                down: linear(&format!("{p}.output.dense"))?,
                out_norm: norm(&format!("{p}.output.LayerNorm"))?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Weights {
        embeddings,
        layers,
        heads: c.num_attention_heads,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn gelu_matches_known_values() {
        // Exact 0.5·x·(1 + erf(x/√2)) at these points.
        for (x, want) in [
            (-3.0, -0.004_049_729_7),
            (-1.0, -0.158_655_25),
            (0.0, 0.0),
            (0.5, 0.345_731_37),
            (1.0, 0.841_344_8),
            (2.0, 1.954_499_7),
        ] {
            assert!((super::gelu(x) - want).abs() < 1e-6, "gelu({x})");
        }
    }
}
