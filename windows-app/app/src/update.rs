//! Atualizações oficiais: manifesto assinado, download limitado e troca do executável
//! pelo próprio app, voltando à versão anterior se a nova não abrir.

use crate::server::http_agent;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const REPOSITORY: Option<&str> = option_env!("KEEP_GITHUB_REPOSITORY");
const PUBLIC_KEY: Option<&str> = option_env!("KEEP_UPDATE_PUBLIC_KEY");
const LIMIT: u64 = 128 * 1024 * 1024;
/// Nome do executável publicado nas Releases.
pub const PACKAGE: &str = "keep-portable.exe";
/// Pasta temporária ao lado do executável: na mesma unidade, a troca é só renomear.
const STAGE: &str = ".keep-update";
/// Argumento com que a versão nova é aberta; ela confirma criando o arquivo indicado.
const ACK_FLAG: &str = "--keep-update-ack";
const START_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Clone, Debug, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Release {
    #[serde(rename = "tag_name")]
    pub version: String,
    pub assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    files: Vec<ManifestFile>,
}

#[derive(Deserialize)]
struct ManifestFile {
    name: String,
    sha256: String,
}

pub fn check() -> Result<Option<Release>> {
    let repository = REPOSITORY
        .filter(|r| !r.is_empty())
        .context("este build local não consulta atualizações")?;
    let mut response = http_agent()
        .get(format!("https://api.github.com/repos/{repository}/releases/latest"))
        .header("Accept", "application/vnd.github+json")
        .call()?;
    let release: Release = response.body_mut().read_json()?;
    Ok(is_newer(release.version.trim_start_matches('v'), env!("CARGO_PKG_VERSION"))
        .then_some(release))
}

fn is_newer(candidate: &str, current: &str) -> bool {
    fn parse(version: &str) -> Option<[u64; 3]> {
        let mut parts = version.split('.').map(|p| p.parse().ok());
        let parsed = [parts.next()??, parts.next()??, parts.next()??];
        parts.next().is_none().then_some(parsed)
    }
    matches!((parse(candidate), parse(current)), (Some(a), Some(b)) if a > b)
}

fn asset<'a>(release: &'a Release, name: &str) -> Result<&'a Asset> {
    let mut matches = release.assets.iter().filter(|a| a.name == name);
    let result =
        matches.next().context("a Release ainda não contém todos os arquivos de atualização")?;
    ensure!(matches.next().is_none(), "arquivo duplicado na Release");
    let repository = REPOSITORY.context("repositório não configurado")?;
    ensure!(
        result.browser_download_url.starts_with(&format!(
            "https://github.com/{repository}/releases/download/{}/",
            release.version
        )),
        "endereço de atualização não autorizado"
    );
    Ok(result)
}

fn download(asset: &Asset, limit: u64, mut progress: impl FnMut(u64)) -> Result<Vec<u8>> {
    let mut response = crate::server::http_agent_with_timeout(Duration::from_secs(600))
        .get(&asset.browser_download_url)
        .call()?;
    ensure!(response.status().is_success(), "o servidor recusou o download");
    let mut reader = response.body_mut().as_reader().take(limit + 1);
    let mut result = Vec::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        result.extend_from_slice(&buffer[..n]);
        ensure!(result.len() as u64 <= limit, "arquivo de atualização grande demais");
        progress(result.len() as u64);
    }
    Ok(result)
}

fn verify_manifest(bytes: &[u8], signature: &[u8], key: &str) -> Result<Manifest> {
    let key: [u8; 32] = STANDARD
        .decode(key.trim())?
        .try_into()
        .map_err(|_| anyhow::anyhow!("chave pública inválida"))?;
    let signature = Signature::from_slice(signature)?;
    VerifyingKey::from_bytes(&key)?
        .verify_strict(bytes, &signature)
        .context("a assinatura da atualização não confere")?;
    Ok(serde_json::from_slice(bytes)?)
}

pub fn prepare(release: &Release, progress: impl FnMut(u64)) -> Result<Prepared> {
    let key = PUBLIC_KEY
        .context("este build não tem a chave de atualização; baixe uma versão oficial")?;
    let bytes = download(asset(release, "update.json")?, 64 * 1024, |_| {})?;
    let signature = download(asset(release, "update.sig")?, 64, |_| {})?;
    let manifest = verify_manifest(&bytes, &signature, key)?;
    let version = release.version.trim_start_matches('v');
    ensure!(manifest.version == version, "versão do manifesto incorreta");
    let entry =
        manifest.files.iter().find(|f| f.name == PACKAGE).context("pacote ausente no manifesto")?;
    // O próprio arquivo em execução é substituído, mesmo que tenha sido renomeado.
    let mut prepared = Prepared::reserve(std::env::current_exe()?)?;
    let package = download(asset(release, PACKAGE)?, LIMIT, progress)?;
    prepared.store(&package)?;
    ensure!(prepared.hash == entry.sha256, "o pacote está corrompido");
    Ok(prepared)
}

/// Apaga a pasta de atualização, a menos que ela esteja em uso. A trava de uma
/// atualização em andamento e um executável aberto não podem ser apagados; nesse caso
/// nada mais é tocado.
fn discard(stage: &Path) -> bool {
    for name in ["lock", "previous.exe"] {
        match fs::remove_file(stage.join(name)) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    fs::remove_dir_all(stage).is_ok()
}

fn stage_of(target: &Path) -> Result<PathBuf> {
    Ok(target.parent().context("pasta do app ausente")?.join(STAGE))
}

/// Atualização em preparo ou pronta. Largar o valor descarta os arquivos dela.
pub struct Prepared {
    stage: PathBuf,
    target: PathBuf,
    hash: String,
    /// Impede que outra janela do Keep apague esta preparação.
    lock: Option<File>,
    /// A versão anterior não voltou ao lugar: a pasta é a única cópia dela.
    preserve: bool,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if !self.preserve {
            self.lock = None;
            discard(&self.stage);
        }
    }
}

impl Prepared {
    /// Reserva a pasta antes do download, para falhar cedo se não der para gravar.
    fn reserve(target: PathBuf) -> Result<Self> {
        let stage = stage_of(&target)?;
        // Sobra de uma tentativa interrompida.
        discard(&stage);
        fs::create_dir(&stage).context("não é possível preparar a atualização nesta pasta; confira as permissões ou se há outra atualização em andamento")?;
        let mut prepared = Self { stage, target, hash: String::new(), lock: None, preserve: false };
        let lock = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(prepared.stage.join("lock"))?;
        prepared.lock = Some(lock);
        Ok(prepared)
    }

    fn store(&mut self, package: &[u8]) -> Result<()> {
        let mut out = File::create(self.stage.join("payload.exe"))?;
        out.write_all(package)?;
        out.sync_all()?;
        self.hash = format!("{:x}", Sha256::digest(package));
        Ok(())
    }

    /// Troca o executável e abre a versão nova. Em caso de sucesso, quem chamou deve
    /// fechar o app; em caso de erro, a versão anterior já voltou ao lugar.
    /// Bloqueia: chame fora da thread da interface.
    pub fn apply(mut self) -> Result<()> {
        self.apply_within(START_TIMEOUT)
    }

    fn apply_within(&mut self, timeout: Duration) -> Result<()> {
        let payload = self.stage.join("payload.exe");
        ensure!(
            format!("{:x}", Sha256::digest(fs::read(&payload)?)) == self.hash,
            "o pacote foi alterado após o download"
        );
        // O Windows deixa renomear um executável aberto.
        fs::rename(&self.target, self.stage.join("previous.exe"))
            .context("não foi possível substituir o executável")?;
        fs::rename(&payload, &self.target)
            .context("não foi possível instalar a versão nova")
            .and_then(|()| start_and_confirm(&self.target, &self.stage.join("ready"), timeout))
            .map_err(|error| self.restore(error))
    }

    fn restore(&mut self, cause: anyhow::Error) -> anyhow::Error {
        // A versão nova pode nem existir mais, por exemplo se o antivírus a removeu.
        let _ = fs::rename(&self.target, self.stage.join("failed.exe"));
        let previous = self.stage.join("previous.exe");
        match fs::rename(&previous, &self.target) {
            Ok(()) => cause,
            Err(error) => {
                self.preserve = true;
                cause
                    .context(format!("a versão anterior ficou em {} ({error})", previous.display()))
            }
        }
    }
}

fn start_and_confirm(target: &Path, ready: &Path, timeout: Duration) -> Result<()> {
    let mut command = Command::new(target);
    command.arg(ACK_FLAG).arg(ready);
    if let Some(dir) = target.parent() {
        command.current_dir(dir);
    }
    let mut app = command.spawn().context("o Windows não deixou abrir a versão nova")?;
    let deadline = Instant::now() + timeout;
    loop {
        let exited = matches!(app.try_wait(), Ok(Some(_)));
        // Conferida depois da saída: confirmar e fechar em seguida ainda vale.
        if ready.is_file() {
            return Ok(());
        }
        if exited || Instant::now() > deadline {
            let _ = app.kill();
            let _ = app.wait();
            bail!("a versão nova não confirmou que abriu");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Chamado depois de criar a interface: confirma ao atualizador que esta versão abriu
/// e limpa a pasta de atualização quando a anterior já tiver saído.
pub fn finish_startup() {
    let Some(stage) = std::env::current_exe().ok().and_then(|exe| stage_of(&exe).ok()) else {
        return;
    };
    let ready = stage.join("ready");
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(OsStr::new(ACK_FLAG))
        && args.next().is_some_and(|path| Path::new(&path) == ready)
    {
        let _ = fs::write(&ready, b"ready");
    }
    if !stage.is_dir() {
        return;
    }
    let cleanup = std::thread::Builder::new().name("update-cleanup".into()).spawn(move || {
        // Dá tempo a quem atualizou de ler a confirmação, inclusive o script da 0.1.4.
        std::thread::sleep(Duration::from_secs(5));
        for _ in 0..30 {
            if !stage.is_dir() || discard(&stage) {
                break;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
    if let Err(error) = cleanup {
        log::warn!("limpeza da atualização adiada: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_numerically() {
        assert!(is_newer("0.10.0", "0.9.5"));
        for v in ["0.1.0", "0.0.9", "1.0.0-beta", "1.0"] {
            assert!(!is_newer(v, "0.1.0"));
        }
    }

    #[test]
    fn rejects_unsigned_manifest() {
        assert!(verify_manifest(b"{}", &[0; 64], &STANDARD.encode([1; 32])).is_err());
    }

    #[test]
    fn accepts_signed_manifest_and_rejects_tampering() {
        use ed25519_dalek::{Signer, SigningKey};
        let key = SigningKey::from_bytes(&[7; 32]);
        let bytes = br#"{"version":"0.1.4","files":[]}"#;
        let signature = key.sign(bytes).to_bytes();
        let public = STANDARD.encode(key.verifying_key().to_bytes());
        assert_eq!(verify_manifest(bytes, &signature, &public).unwrap().version, "0.1.4");
        assert!(verify_manifest(b"changed", &signature, &public).is_err());
        assert!(verify_manifest(bytes, &signature[..63], &public).is_err());
    }

    /// Compila um programa mínimo que faz o papel de uma versão do app.
    fn program(dir: &Path, name: &str, body: &str) -> PathBuf {
        let source = dir.join(format!("{name}.rs"));
        fs::write(&source, format!("fn main() {{ {body} }}")).unwrap();
        let exe = dir.join(format!("{name}.exe"));
        let status = Command::new("rustc")
            .args(["--crate-name", "fixture"])
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap();
        assert!(status.success());
        exe
    }

    /// Pasta com acento e apóstrofo, com a "versão antiga" aberta, como numa troca real.
    fn running_app(label: &str) -> (PathBuf, PathBuf, std::process::Child) {
        let root = std::env::temp_dir()
            .join(format!("keep update ' ação {label} {}", rand::random::<u32>()));
        fs::create_dir_all(&root).unwrap();
        let old =
            program(&root, "antiga", "std::thread::sleep(std::time::Duration::from_secs(60))");
        let target = root.join("meu keep.exe");
        fs::copy(old, &target).unwrap();
        fs::write(root.join("vizinho.txt"), "preserve-me").unwrap();
        let process = Command::new(&target).spawn().unwrap();
        (root, target, process)
    }

    fn finish(root: PathBuf, mut old: std::process::Child) {
        old.kill().unwrap();
        old.wait().unwrap();
        let stage = root.join(STAGE);
        assert!(!stage.exists() || discard(&stage), "sem o processo antigo a pasta sai");
        assert_eq!(fs::read_to_string(root.join("vizinho.txt")).unwrap(), "preserve-me");
        for _ in 0..50 {
            if fs::remove_dir_all(&root).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("não foi possível limpar {}", root.display());
    }

    #[test]
    fn swaps_a_running_executable_and_waits_for_the_new_one() {
        let (root, target, old) = running_app("troca");
        let new = program(
            &root,
            "nova",
            r#"let args: Vec<_> = std::env::args_os().collect();
               std::fs::write(&args[2], b"ready").unwrap();"#,
        );
        let package = fs::read(new).unwrap();
        let mut prepared = Prepared::reserve(target.clone()).unwrap();
        prepared.store(&package).unwrap();
        prepared.apply_within(Duration::from_secs(20)).unwrap();
        assert_eq!(fs::read(&target).unwrap(), package);
        drop(prepared);
        assert!(root.join(STAGE).join("previous.exe").exists(), "em uso, a cópia fica");
        finish(root, old);
    }

    #[test]
    fn restores_the_previous_version_when_the_new_one_fails() {
        for (label, body) in [
            ("saiu", "std::process::exit(1)"),
            ("travou", "std::thread::sleep(std::time::Duration::from_secs(60))"),
        ] {
            let (root, target, old) = running_app(label);
            let before = fs::read(&target).unwrap();
            let new = program(&root, "nova", body);
            let mut prepared = Prepared::reserve(target.clone()).unwrap();
            prepared.store(&fs::read(new).unwrap()).unwrap();
            assert!(prepared.apply_within(Duration::from_secs(3)).is_err());
            assert_eq!(fs::read(&target).unwrap(), before, "volta o executável anterior");
            drop(prepared);
            assert!(!root.join(STAGE).exists());
            finish(root, old);
        }
    }

    #[test]
    fn restores_when_windows_refuses_to_start_the_new_file() {
        let (root, target, old) = running_app("recusado");
        let before = fs::read(&target).unwrap();
        let mut prepared = Prepared::reserve(target.clone()).unwrap();
        prepared.store(b"isto nao e um programa").unwrap();
        assert!(prepared.apply_within(Duration::from_secs(3)).is_err());
        assert_eq!(fs::read(&target).unwrap(), before);
        drop(prepared);
        assert!(!root.join(STAGE).exists());
        finish(root, old);
    }

    #[test]
    fn a_second_window_cannot_discard_an_update_in_progress() {
        let (root, target, old) = running_app("trava");
        let prepared = Prepared::reserve(target.clone()).unwrap();
        assert!(!discard(&root.join(STAGE)));
        assert!(Prepared::reserve(target).is_err());
        drop(prepared);
        assert!(!root.join(STAGE).exists());
        finish(root, old);
    }
}
