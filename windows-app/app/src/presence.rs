//! Status no Discord (Rich Presence), pela conexão local do aplicativo de desktop.
//! Fechar a conexão apaga o status, então ele nunca fica preso depois da transmissão.

use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    sync::mpsc::{self, RecvTimeoutError},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::server::Server;

/// O Discord limita a frequência das mudanças.
const MIN_INTERVAL: Duration = Duration::from_secs(5);
/// Reenvia de tempos em tempos para voltar se o Discord for aberto ou reiniciado.
const REFRESH: Duration = Duration::from_secs(15);
const MAX_FRAME: u32 = 64 * 1024;

const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;
const CLOSE: u32 = 2;
const PING: u32 = 3;
const PONG: u32 = 4;

const REPOSITORY: Option<&str> = option_env!("KEEP_GITHUB_REPOSITORY");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    pub viewers: usize,
    /// Início da transmissão, em segundos desde 1970.
    pub started: u64,
    /// Link do botão "Assistir"; sem ele não há botão.
    pub link: Option<String>,
}

/// Enquanto existir, mostra o status. Largar este valor o apaga.
pub struct Presence {
    sender: mpsc::Sender<Activity>,
    last: Option<Activity>,
}

impl Presence {
    pub fn start(server: Server) -> Self {
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("discord-status".into())
            .spawn(move || run(server, receiver));
        if let Err(error) = spawned {
            log::warn!("status do Discord indisponível: {error}");
        }
        Self { sender, last: None }
    }

    pub fn update(&mut self, activity: Activity) {
        if self.last.as_ref() != Some(&activity) {
            let _ = self.sender.send(activity.clone());
            self.last = Some(activity);
        }
    }
}

fn run(server: Server, receiver: mpsc::Receiver<Activity>) {
    let Ok(mut activity) = receiver.recv() else {
        return;
    };
    let mut client_id = None;
    let mut connection = None;
    let mut reported = false;
    loop {
        let sent = Instant::now();
        match publish(&server, &mut client_id, &mut connection, &activity) {
            Ok(()) => reported = false,
            Err(error) => {
                connection = None;
                // Discord fechado é normal: uma linha no registro basta.
                if !reported {
                    log::info!("status do Discord não enviado: {error:#}");
                    reported = true;
                }
            }
        }
        let mut changed = false;
        loop {
            let wait = if changed { MIN_INTERVAL } else { REFRESH };
            match receiver.recv_timeout(wait.saturating_sub(sent.elapsed())) {
                Ok(newer) => {
                    activity = newer;
                    changed = true;
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

fn publish(
    server: &Server,
    client_id: &mut Option<String>,
    connection: &mut Option<Connection<File>>,
    activity: &Activity,
) -> Result<()> {
    if connection.is_none() {
        let id = match client_id {
            Some(id) => id,
            // O mesmo aplicativo do Discord usado no login.
            None => client_id.insert(server.oauth_settings()?.client_id),
        };
        *connection = Some(connect(id)?);
    }
    let image = REPOSITORY.filter(|repository| !repository.is_empty()).map(|repository| {
        format!("https://raw.githubusercontent.com/{repository}/main/app/assets/keep.png")
    });
    connection.as_mut().context("sem conexão")?.set_activity(payload(activity, image.as_deref()))
}

/// O Discord atende em uma de dez portas locais.
fn connect(client_id: &str) -> Result<Connection<File>> {
    let pipe = (0..10)
        .find_map(|n| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(format!(r"\\.\pipe\discord-ipc-{n}"))
                .ok()
        })
        .context("o Discord não está aberto")?;
    Connection::handshake(pipe, client_id)
}

fn payload(activity: &Activity, image: Option<&str>) -> Value {
    let state = match activity.viewers {
        0 => "Ninguém assistindo".to_owned(),
        1 => "1 pessoa assistindo".to_owned(),
        n => format!("{n} pessoas assistindo"),
    };
    let mut payload = json!({
        "details": "Transmitindo a tela",
        "state": state,
        "timestamps": { "start": activity.started },
        "instance": false,
    });
    if let Some(image) = image {
        payload["assets"] = json!({ "large_image": image, "large_text": "Keep" });
    }
    // O Discord recusa endereços de botão com mais de 512 caracteres.
    if let Some(link) = activity.link.as_deref().filter(|link| link.len() <= 512) {
        payload["buttons"] = json!([{ "label": "Assistir", "url": link }]);
    }
    payload
}

struct Connection<S> {
    stream: S,
    nonce: u64,
}

impl<S: Read + Write> Connection<S> {
    fn handshake(stream: S, client_id: &str) -> Result<Self> {
        let mut connection = Self { stream, nonce: 0 };
        connection.send(HANDSHAKE, &json!({ "v": 1, "client_id": client_id }))?;
        let ready = connection.receive()?;
        ensure!(ready["evt"] == "READY", "o Discord recusou a conexão: {ready}");
        Ok(connection)
    }

    fn set_activity(&mut self, activity: Value) -> Result<()> {
        self.nonce += 1;
        let nonce = self.nonce.to_string();
        self.send(
            FRAME,
            &json!({
                "cmd": "SET_ACTIVITY",
                "args": { "pid": std::process::id(), "activity": activity },
                "nonce": nonce,
            }),
        )?;
        loop {
            let answer = self.receive()?;
            if answer["nonce"] == nonce.as_str() {
                ensure!(answer["evt"] != "ERROR", "o Discord recusou o status: {}", answer["data"]);
                return Ok(());
            }
        }
    }

    fn send(&mut self, opcode: u32, body: &Value) -> Result<()> {
        let body = serde_json::to_vec(body)?;
        // Cabeçalho e corpo numa gravação só.
        let mut frame = Vec::with_capacity(8 + body.len());
        frame.extend_from_slice(&opcode.to_le_bytes());
        frame.extend_from_slice(&u32::try_from(body.len())?.to_le_bytes());
        frame.extend_from_slice(&body);
        self.stream.write_all(&frame)?;
        Ok(())
    }

    /// Próxima mensagem com conteúdo; responde aos testes de conexão no caminho.
    fn receive(&mut self) -> Result<Value> {
        loop {
            let mut header = [0u8; 8];
            self.stream.read_exact(&mut header)?;
            let [a, b, c, d, e, f, g, h] = header;
            let opcode = u32::from_le_bytes([a, b, c, d]);
            let length = u32::from_le_bytes([e, f, g, h]);
            ensure!(length <= MAX_FRAME, "resposta grande demais do Discord");
            let mut body = vec![0; length as usize];
            self.stream.read_exact(&mut body)?;
            let body: Value = serde_json::from_slice(&body)?;
            match opcode {
                FRAME => return Ok(body),
                PING => self.send(PONG, &body)?,
                CLOSE => bail!("o Discord encerrou a conexão: {body}"),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, io};

    /// Discord de mentira: entrega as respostas preparadas e guarda o que recebeu.
    #[derive(Default)]
    struct Fake {
        incoming: VecDeque<u8>,
        outgoing: Vec<u8>,
    }

    impl Fake {
        fn answer(mut self, opcode: u32, body: Value) -> Self {
            let body = serde_json::to_vec(&body).unwrap();
            self.incoming.extend(opcode.to_le_bytes());
            self.incoming.extend((body.len() as u32).to_le_bytes());
            self.incoming.extend(body);
            self
        }

        fn sent(&self) -> Vec<(u32, Value)> {
            let mut rest = &self.outgoing[..];
            let mut frames = Vec::new();
            while !rest.is_empty() {
                let opcode = u32::from_le_bytes(rest[..4].try_into().unwrap());
                let length = u32::from_le_bytes(rest[4..8].try_into().unwrap()) as usize;
                frames.push((opcode, serde_json::from_slice(&rest[8..8 + length]).unwrap()));
                rest = &rest[8 + length..];
            }
            frames
        }
    }

    impl Read for Fake {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.incoming.read(buffer)
        }
    }

    impl Write for Fake {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.outgoing.extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn activity() -> Activity {
        Activity { viewers: 3, started: 1_800_000_000, link: None }
    }

    #[test]
    fn describes_the_stream() {
        let plain = payload(&activity(), None);
        assert_eq!(plain["state"], "3 pessoas assistindo");
        assert_eq!(plain["timestamps"]["start"], 1_800_000_000u64);
        assert!(plain.get("buttons").is_none() && plain.get("assets").is_none());
        let linked =
            Activity { viewers: 1, link: Some("https://keep.example/r".into()), ..activity() };
        let full = payload(&linked, Some("https://example/icon.png"));
        assert_eq!(full["state"], "1 pessoa assistindo");
        assert_eq!(full["buttons"][0]["url"], "https://keep.example/r");
        assert_eq!(full["assets"]["large_image"], "https://example/icon.png");
    }

    #[test]
    fn follows_the_local_protocol() {
        let fake = Fake::default()
            .answer(FRAME, json!({ "cmd": "DISPATCH", "evt": "READY" }))
            .answer(PING, json!({ "n": 1 }))
            .answer(FRAME, json!({ "cmd": "SET_ACTIVITY", "nonce": "1", "evt": null }));
        let mut connection = Connection::handshake(fake, "123").unwrap();
        connection.set_activity(payload(&activity(), None)).unwrap();
        let sent = connection.stream.sent();
        assert_eq!(sent[0], (HANDSHAKE, json!({ "v": 1, "client_id": "123" })));
        assert_eq!(sent[1].0, FRAME);
        assert_eq!(sent[1].1["cmd"], "SET_ACTIVITY");
        assert_eq!(sent[2], (PONG, json!({ "n": 1 })));
    }

    #[test]
    fn reports_refusals() {
        let closed = Fake::default().answer(CLOSE, json!({ "code": 4000 }));
        assert!(Connection::handshake(closed, "bad").is_err());
        let refused = Fake::default()
            .answer(FRAME, json!({ "evt": "READY" }))
            .answer(FRAME, json!({ "nonce": "1", "evt": "ERROR", "data": {} }));
        let mut connection = Connection::handshake(refused, "123").unwrap();
        assert!(connection.set_activity(json!({})).is_err());
    }
}
