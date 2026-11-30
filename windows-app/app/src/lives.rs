//! Quem está ao vivo: uma conexão que o servidor usa para avisar as mudanças. Largar
//! o [`Watcher`] fecha a conexão.

use std::time::Duration;

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::{
    sync::oneshot,
    time::{Instant, sleep, sleep_until, timeout},
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{
        Error, Message,
        client::IntoClientRequest,
        http::{HeaderValue, header::AUTHORIZATION},
    },
};

use crate::{
    account::Account,
    server::{Server, USER_AGENT, Unauthorized},
};

const PING_EVERY: Duration = Duration::from_secs(30);
/// Sem nenhuma resposta por esse tempo, a conexão está morta.
const SILENCE_LIMIT: Duration = Duration::from_secs(70);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MIN_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Recusas que só mudam com uma ação da pessoa ou do dono do servidor.
const REFUSED_BACKOFF: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Live {
    pub room_id: String,
    /// Conta do Discord de quem transmite.
    pub host_id: String,
    pub name: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
    /// Página para assistir.
    pub url: String,
    pub viewers: u32,
}

#[derive(Debug)]
pub enum Update {
    Lives(Vec<Live>),
    /// Sem conexão; a lista anterior deixou de valer.
    Offline(String),
}

pub struct Watcher {
    /// Largar este canal encerra a tarefa.
    _stop: oneshot::Sender<()>,
}

impl Watcher {
    /// `report` recebe as novidades; `renewed`, a sessão quando precisar ser renovada.
    pub fn start(
        server: Server,
        account: Account,
        report: impl Fn(Update) + Send + 'static,
        renewed: impl Fn(Account) + Send + 'static,
    ) -> Result<Self> {
        let (stop, stopped) = oneshot::channel();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        std::thread::Builder::new().name("lives".into()).spawn(move || {
            runtime.block_on(async {
                tokio::select! {
                    _ = stopped => {}
                    () = watch(server, account, report, renewed) => {}
                }
            });
        })?;
        Ok(Self { _stop: stop })
    }
}

async fn watch(
    server: Server,
    mut account: Account,
    report: impl Fn(Update),
    renewed: impl Fn(Account),
) {
    let url = server.lives_socket_url();
    let mut backoff = MIN_BACKOFF;
    loop {
        // A renovação usa chamadas que bloqueiam.
        let (current, target) = (account.clone(), server.clone());
        let refreshed = tokio::task::spawn_blocking(move || {
            let mut account = current;
            account.access_token(&target).map(str::to_owned).map(|token| (account, token))
        })
        .await;
        let (failure, wait) = match refreshed {
            Ok(Ok((fresh, token))) => {
                if fresh.expires_at() != account.expires_at() {
                    renewed(fresh.clone());
                }
                account = fresh;
                match connection(&url, &token, &report).await {
                    Ok(received) => {
                        if received {
                            backoff = MIN_BACKOFF;
                        }
                        ("A conexão caiu.".to_owned(), backoff)
                    }
                    Err(Refusal::Refused(message)) => (message.to_owned(), REFUSED_BACKOFF),
                    Err(Refusal::Failed(message)) => (message, backoff),
                }
            }
            Ok(Err(error)) if error.downcast_ref::<Unauthorized>().is_some() => {
                (error.to_string(), REFUSED_BACKOFF)
            }
            Ok(Err(error)) => (connection_problem(format!("{error:#}")), backoff),
            Err(error) => (connection_problem(error), backoff),
        };
        log::debug!("lista de lives: {failure}");
        report(Update::Offline(failure));
        sleep(wait).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

enum Refusal {
    Refused(&'static str),
    Failed(String),
}

/// O que a pessoa lê quando a causa é técnica; o detalhe, muitas vezes em inglês, vai só
/// para o registro.
fn connection_problem(detail: impl std::fmt::Display) -> String {
    log::warn!("lista de lives: {detail}");
    "Não foi possível conectar ao servidor Keep.".to_owned()
}

fn refusal(error: Error) -> Refusal {
    let Error::Http(response) = error else {
        return Refusal::Failed(connection_problem(error));
    };
    match response.status().as_u16() {
        401 => Refusal::Refused("Entre com o Discord novamente."),
        403 => Refusal::Refused("Sua conta não está em um servidor autorizado."),
        404 => Refusal::Refused("O servidor Keep ainda não tem a lista de lives."),
        status => Refusal::Failed(format!("O servidor Keep respondeu {status}.")),
    }
}

/// Escuta até a conexão cair. `true` se chegou ao menos uma lista.
async fn connection(url: &str, token: &str, report: &impl Fn(Update)) -> Result<bool, Refusal> {
    let invalid = |detail: String| Refusal::Failed(connection_problem(detail));
    let mut request = url.into_client_request().map_err(|e| invalid(e.to_string()))?;
    let headers = request.headers_mut();
    let bearer =
        HeaderValue::from_str(&format!("Bearer {token}")).map_err(|e| invalid(e.to_string()))?;
    headers.insert(AUTHORIZATION, bearer);
    headers.insert("User-Agent", HeaderValue::from_static(USER_AGENT));
    let (socket, _) = match timeout(CONNECT_TIMEOUT, connect_async(request)).await {
        Ok(result) => result.map_err(refusal)?,
        Err(_) => return Err(invalid("tempo esgotado ao conectar".to_owned())),
    };
    let (mut sink, mut stream) = socket.split();
    let mut ping = Instant::now() + PING_EVERY;
    let mut heard = Instant::now();
    let mut received = false;
    loop {
        tokio::select! {
            incoming = stream.next() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    heard = Instant::now();
                    if let Some(lives) = parse(text.as_str()) {
                        received = true;
                        report(Update::Lives(lives));
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return Ok(received),
                Some(Ok(_)) => heard = Instant::now(),
            },
            () = sleep_until(ping) => {
                ping += PING_EVERY;
                if heard.elapsed() > SILENCE_LIMIT
                    || sink.send(Message::text("ping")).await.is_err()
                {
                    return Ok(received);
                }
            }
        }
    }
}

/// `None` para respostas ao "ping" e mensagens de outro tipo.
fn parse(text: &str) -> Option<Vec<Live>> {
    #[derive(Deserialize)]
    struct Frame {
        r#type: String,
        #[serde(default)]
        lives: Vec<Live>,
    }
    if text == "pong" {
        return None;
    }
    match serde_json::from_str::<Frame>(text) {
        Ok(frame) => (frame.r#type == "lives").then_some(frame.lives),
        Err(error) => {
            log::warn!("lista de lives ignorada: {error}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use tokio_tungstenite::tungstenite::{
        accept_hdr,
        handshake::server::{Request, Response},
    };

    const LIST: &str = r#"{"type":"lives","lives":[{"roomId":"abc","hostId":"42","name":"Ana","url":"https://keep.example/s/abc","viewers":2,"startedAt":1}]}"#;

    #[test]
    fn reads_only_the_list() {
        let lives = parse(LIST).unwrap();
        assert_eq!(
            (lives[0].name.as_str(), lives[0].viewers, &lives[0].avatar_url),
            ("Ana", 2, &None)
        );
        assert_eq!(parse(r#"{"type":"lives","lives":[]}"#), Some(Vec::new()));
        assert_eq!(parse("pong"), None);
        assert_eq!(parse(r#"{"type":"outra"}"#), None);
        assert_eq!(parse("lixo"), None);
    }

    #[test]
    // O tipo do erro é imposto pela biblioteca.
    #[allow(clippy::result_large_err)]
    fn sends_the_session_and_receives_the_list() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Server::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let (seen, asked) = mpsc::channel();
        let host = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let check = |request: &Request, response: Response| {
                let header = |name: &str| {
                    request.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned)
                };
                seen.send((request.uri().path().to_owned(), header("authorization"))).unwrap();
                Ok(response)
            };
            let mut socket = accept_hdr(stream, check).unwrap();
            socket.send(Message::text(LIST)).unwrap();
            // Largar o observador precisa fechar a conexão.
            loop {
                match socket.read() {
                    Ok(Message::Close(_)) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
        let (updates, received) = mpsc::channel();
        let account = Account::signed_in_for_test(&server, "segredo");
        let watcher = Watcher::start(
            server,
            account,
            move |update| {
                let _ = updates.send(update);
            },
            |_| panic!("a sessão ainda vale"),
        )
        .unwrap();
        let wait = Duration::from_secs(10);
        let (path, authorization) = asked.recv_timeout(wait).unwrap();
        assert_eq!(path, "/api/app/lives");
        assert_eq!(authorization.as_deref(), Some("Bearer segredo"));
        let Update::Lives(lives) = received.recv_timeout(wait).unwrap() else {
            panic!("esperava a lista");
        };
        assert_eq!(lives[0].room_id, "abc");
        drop(watcher);
        host.join().unwrap();
    }

    #[test]
    fn an_unreachable_server_is_explained_in_portuguese() {
        // Porta fechada: o erro da biblioteca de rede é em inglês.
        let server = Server::new("http://127.0.0.1:9").unwrap();
        let (updates, received) = mpsc::channel();
        let account = Account::signed_in_for_test(&server, "segredo");
        let _watcher = Watcher::start(
            server,
            account,
            move |update| {
                let _ = updates.send(update);
            },
            |_| panic!("a sessão ainda vale"),
        )
        .unwrap();
        let Update::Offline(problem) = received.recv_timeout(Duration::from_secs(30)).unwrap()
        else {
            panic!("esperava a falha");
        };
        assert_eq!(problem, "Não foi possível conectar ao servidor Keep.");
    }

    #[test]
    fn explains_refusals() {
        use tokio_tungstenite::tungstenite::http;
        let refuse = |status: u16| {
            let response = http::Response::builder().status(status).body(None).unwrap();
            refusal(Error::Http(Box::new(response)))
        };
        assert!(matches!(refuse(403), Refusal::Refused(text) if text.contains("autorizado")));
        assert!(matches!(refuse(404), Refusal::Refused(_)));
        assert!(matches!(refuse(502), Refusal::Failed(_)));
    }
}
