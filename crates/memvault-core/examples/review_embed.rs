//! Offline BGE-small-zh replay helper. Both texts and vectors stay on pipes.
use fastembed::{Pooling, TextEmbedding, TokenizerFiles, UserDefinedEmbeddingModel};
use std::{env, fs, io, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env::args_os().nth(1).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected local BGE snapshot directory",
        )
    })?);
    let files = TokenizerFiles {
        tokenizer_file: fs::read(root.join("tokenizer.json"))?,
        config_file: fs::read(root.join("config.json"))?,
        special_tokens_map_file: fs::read(root.join("special_tokens_map.json"))?,
        tokenizer_config_file: fs::read(root.join("tokenizer_config.json"))?,
    };
    let model = UserDefinedEmbeddingModel::new(fs::read(root.join("onnx/model.onnx"))?, files)
        .with_pooling(Pooling::Cls);
    let mut encoder = TextEmbedding::try_new_from_user_defined(model, Default::default())?;
    let texts: Vec<String> = serde_json::from_reader(io::stdin().lock())?;
    let vectors = encoder.embed(&texts, Some(8))?;
    serde_json::to_writer(io::stdout().lock(), &vectors)?;
    Ok(())
}
