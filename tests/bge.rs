//! Parity with llama.cpp's bge-small-en-v1.5 vectors. Needs the model files:
//! set CAIRN_TEST_BGE_DIR to a folder named `bge-small-en-v1.5` (the name selects the
//! query prefix, as the repo id would) holding config.json, tokenizer.json, model.safetensors.

use cairn::bert::Bert;
use cairn::embed::Embedder;

const PREFIX: &str = "Represent this sentence for searching relevant passages: ";

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    dot / (norm(a) * norm(b))
}

fn model() -> Option<Bert> {
    let Ok(dir) = std::env::var("CAIRN_TEST_BGE_DIR") else {
        eprintln!("skipping bge parity: set CAIRN_TEST_BGE_DIR to the bge-small-en-v1.5 files");
        return None;
    };
    Some(Bert::load(&dir).unwrap())
}

#[test]
fn matches_reference_embeddings() {
    let Some(bert) = model() else { return };
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/bge_small_reference.json")).unwrap();
    let texts: Vec<String> = serde_json::from_value(fixture["texts"].clone()).unwrap();
    let want: Vec<Vec<f32>> = serde_json::from_value(fixture["embeddings"].clone()).unwrap();
    let batched = bert.embed(&texts).unwrap();
    assert_eq!(batched.len(), texts.len());
    for ((text, want), batched) in texts.iter().zip(&want).zip(&batched) {
        let alone = bert
            .embed(std::slice::from_ref(text))
            .unwrap()
            .pop()
            .unwrap();
        let (c, cb) = (cosine(&alone, want), cosine(batched, want));
        eprintln!("cosine {c:.6} alone, {cb:.6} batched  {text}");
        assert!(c >= 0.9999, "cosine {c} for {text:?}");
        assert!(cb >= 0.9999, "cosine {cb} in a batch for {text:?}");
    }
}

#[test]
fn queries_get_the_instruction_prefix() {
    let Some(bert) = model() else { return };
    let q = "how are passwords protected";
    let doc = bert
        .embed(&[format!("{PREFIX}{q}")])
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(bert.embed_query(q).unwrap(), doc);
}
