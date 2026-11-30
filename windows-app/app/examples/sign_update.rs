//! Ferramenta de publicação. A chave privada só deve existir no secret do CI e num backup seguro.
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

/// Igual a `keep::update::PACKAGE`. Sem depender do app, a ferramenta compila rápido.
const PACKAGE: &str = "keep-portable.exe";

fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("keygen") {
        let key = SigningKey::from_bytes(&rand::random());
        println!("KEEP_UPDATE_SIGNING_KEY={}", STANDARD.encode(key.to_bytes()));
        println!("KEEP_UPDATE_PUBLIC_KEY={}", STANDARD.encode(key.verifying_key().to_bytes()));
        return Ok(());
    }
    let seed: [u8; 32] = STANDARD
        .decode(std::env::var("KEEP_UPDATE_SIGNING_KEY")?.trim())?
        .try_into()
        .map_err(|_| anyhow::anyhow!("chave privada inválida"))?;
    let key = SigningKey::from_bytes(&seed);
    ensure!(
        STANDARD.encode(key.verifying_key().to_bytes()) == std::env::var("KEEP_UPDATE_PUBLIC_KEY")?,
        "a chave pública do build não corresponde ao secret de assinatura"
    );
    let dir = PathBuf::from(std::env::args().nth(1).context("informe a pasta dos pacotes")?);
    let version = env!("CARGO_PKG_VERSION");
    let hash = format!("{:x}", Sha256::digest(fs::read(dir.join(PACKAGE))?));
    let files = serde_json::json!([{"name": PACKAGE, "sha256": hash}]);
    let bytes = serde_json::to_vec(&serde_json::json!({"version": version, "files": files}))?;
    fs::write(dir.join("update.sig"), key.sign(&bytes).to_bytes())?;
    fs::write(dir.join("update.json"), bytes)?;
    Ok(())
}
