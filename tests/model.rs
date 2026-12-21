//! The real model. Skipped where it is not installed: `twin index` installs it.
mod support;
use support::{GREET, PY_SUM, SUM, SUM_REWRITTEN};
use twin::model::{Embedder, Model, is_installed, model_dir};

#[test]
fn a_rewritten_function_is_closer_than_another_one() {
    let folder = model_dir();
    if !is_installed(&folder) {
        eprintln!("skipped: no model in {}", folder.display());
        return;
    }
    let texts: Vec<String> = [SUM, SUM_REWRITTEN, GREET, PY_SUM].iter().map(|code| format!("task: sentence similarity | query: {code}")).collect();
    for gpu in [false, cfg!(target_os = "macos")] {
        check(&Model::load_on(&folder, gpu).unwrap().embed(&texts).unwrap());
    }
}

fn check(vectors: &[Vec<f32>]) {
    let dot = |a: usize, b: usize| vectors[a].iter().zip(&vectors[b]).map(|(x, y)| x * y).sum::<f32>();
    assert_eq!(vectors[0].len(), 256);
    assert!((dot(0, 0) - 1.0).abs() < 1e-3, "unit length");
    assert!(dot(0, 1) > dot(0, 2) + 0.05, "{} {}", dot(0, 1), dot(0, 2));
    assert!(dot(0, 3) > dot(0, 2) + 0.05, "across languages too: {} {}", dot(0, 3), dot(0, 2));
}
