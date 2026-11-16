//! BERT sentence encoders (bge) run in-process: tokenize, a post-LayerNorm encoder,
//! the CLS token as the sentence vector, L2-normalized.

use crate::db::Result;
use crate::embed::Embedder;
use ndarray::{Array1, Array2, Axis, s};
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
    fn forward(&self, x: &Array2<f32>) -> Array2<f32> {
        x.dot(&self.w) + &self.b
    }
}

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
    query: Linear,
    key: Linear,
    value: Linear,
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

    fn forward(&self, ids: &[u32]) -> Vec<f32> {
        let w = &self.weights;
        let e = &w.embeddings;
        let hidden = e.word.ncols();
        let mut x = Array2::from_shape_fn((ids.len(), hidden), |(i, j)| {
            e.word[[ids[i] as usize, j]] + e.position[[i, j]] + e.token_type[j]
        });
        e.norm.apply(&mut x);
        let dh = hidden / w.heads;
        let scale = 1.0 / (dh as f32).sqrt();
        for l in &w.layers {
            let (q, k, v) = (l.query.forward(&x), l.key.forward(&x), l.value.forward(&x));
            let mut ctx = Array2::zeros(x.raw_dim());
            for h in 0..w.heads {
                let cols = s![.., h * dh..(h + 1) * dh];
                let mut scores = q.slice(cols).dot(&k.slice(cols).t());
                for mut row in scores.rows_mut() {
                    let max = row.fold(f32::NEG_INFINITY, |m, v| m.max(*v));
                    row.mapv_inplace(|v| ((v - max) * scale).exp());
                    let sum = row.sum();
                    row /= sum;
                }
                ctx.slice_mut(cols).assign(&scores.dot(&v.slice(cols)));
            }
            let mut a = l.attn_out.forward(&ctx) + &x;
            l.attn_norm.apply(&mut a);
            let mut up = l.up.forward(&a);
            up.mapv_inplace(gelu);
            x = l.down.forward(&up) + &a;
            l.out_norm.apply(&mut x);
        }
        let cls = x.index_axis(Axis(0), 0);
        let norm = cls.dot(&cls).sqrt().max(f32::MIN_POSITIVE);
        cls.iter().map(|v| v / norm).collect()
    }
}

impl Embedder for Bert {
    fn id(&self) -> &str {
        &self.id
    }
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        texts
            .iter()
            .map(|t| {
                let enc = self
                    .tokenizer
                    .encode(t.as_str(), true)
                    .map_err(|e| format!("tokenizing: {e}"))?;
                Ok(self.forward(enc.get_ids()))
            })
            .collect()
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
                query: linear(&format!("{p}.attention.self.query"))?,
                key: linear(&format!("{p}.attention.self.key"))?,
                value: linear(&format!("{p}.attention.self.value"))?,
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
