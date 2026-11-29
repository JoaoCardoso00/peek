//! Chamadas HTTP ao Worker do Keep.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use ureq::{
    Agent, Body,
    http::Response,
    tls::{RootCerts, TlsConfig, TlsProvider},
};

pub const USER_AGENT: &str = concat!("keep-app/", env!("CARGO_PKG_VERSION"));

pub fn http_agent() -> Agent {
    http_agent_with_timeout(Duration::from_secs(15))
}

/// Downloads de atualização podem levar mais tempo que as chamadas normais da API.
pub fn http_agent_with_timeout(timeout: Duration) -> Agent {
    Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(15)))
        .user_agent(USER_AGENT)
        .build()
        .into()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthSettings {
    pub client_id: String,
    pub redirect_uri: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: u64,
    pub user: User,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Room {
    pub room_id: String,
    pub token: String,
    pub room_url: String,
    pub host_name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct IceServer {
    #[serde(deserialize_with = "one_or_many")]
    pub urls: Vec<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub credential: Option<String>,
}

fn one_or_many<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Urls {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Urls::deserialize(deserializer)? {
        Urls::One(url) => vec![url],
        Urls::Many(urls) => urls,
    })
}

/// Uso do TURN da Cloudflare, que retransmite o vídeo quando a conexão direta não dá.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayUsage {
    pub state: RelayState,
    #[serde(default)]
    pub used_bytes: Option<u64>,
    pub limit_bytes: u64,
    pub window_days: u32,
    /// A conta é a dona do bot e pode ver o consumo por live.
    #[serde(default)]
    pub owner: bool,
}

/// Retransmissão consumida por live e por quem transmitiu, num período. Só o dono recebe.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayReport {
    pub state: RelayState,
    pub days: u32,
    pub total_bytes: u64,
    /// Consumo que não corresponde a nenhuma live registrada.
    pub unattributed_bytes: u64,
    pub hosts: Vec<HostUsage>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostUsage {
    pub name: String,
    pub bytes: u64,
    /// Pela conexão de quem transmitiu.
    pub host_bytes: u64,
    /// Somado pelas conexões de quem assistiu.
    pub viewer_bytes: u64,
    pub lives: Vec<LiveUsage>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveUsage {
    /// Em milissegundos desde 1970.
    pub started_at: u64,
    /// Ausente enquanto a live está no ar.
    pub ended_at: Option<u64>,
    pub host_bytes: u64,
    pub viewer_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelayState {
    Ok,
    /// O limite foi atingido e o TURN está desligado.
    Blocked,
    /// O servidor não conseguiu conferir o uso; por segurança, o TURN fica desligado.
    Unknown,
    /// Este servidor não usa o TURN da Cloudflare.
    Off,
}

/// A sessão do Discord expirou ou foi revogada.
#[derive(Debug)]
pub struct Unauthorized;

impl std::fmt::Display for Unauthorized {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Entre com o Discord novamente.")
    }
}

impl std::error::Error for Unauthorized {}

#[derive(Clone)]
pub struct Server {
    base: String,
    agent: Agent,
}

impl Server {
    pub fn new(url: &str) -> Result<Self> {
        Ok(Self { base: normalize_url(url)?, agent: http_agent() })
    }

    pub fn url(&self) -> &str {
        &self.base
    }

    /// Endereço do WebSocket em que o host de uma sala se conecta.
    pub fn host_socket_url(&self, room_id: &str) -> String {
        let socket_base = self.base.replacen("http", "ws", 1);
        format!("{socket_base}/ws?room={room_id}&role=host")
    }

    /// Endereço do WebSocket com a lista de quem está ao vivo.
    pub fn lives_socket_url(&self) -> String {
        format!("{}/api/app/lives", self.base.replacen("http", "ws", 1))
    }

    pub fn oauth_settings(&self) -> Result<OAuthSettings> {
        read(self.agent.get(format!("{}/api/app/oauth", self.base)).call())
    }

    pub fn exchange_code(&self, code: &str, code_verifier: &str) -> Result<Tokens> {
        self.tokens(&serde_json::json!({ "code": code, "codeVerifier": code_verifier }))
    }

    pub fn refresh(&self, refresh_token: &str) -> Result<Tokens> {
        self.tokens(&serde_json::json!({ "refreshToken": refresh_token }))
    }

    fn tokens(&self, body: &serde_json::Value) -> Result<Tokens> {
        read(self.agent.post(format!("{}/api/app/oauth", self.base)).send_json(body))
    }

    /// Cria a sala. `listed` controla se ela aparece na lista de lives; `announce`, se o
    /// bot publica o aviso no canal do Discord.
    pub fn create_room(&self, access_token: &str, listed: bool, announce: bool) -> Result<Room> {
        read(
            self.agent
                .post(format!("{}/api/app/rooms", self.base))
                .header("Authorization", format!("Bearer {access_token}"))
                .send_json(serde_json::json!({ "listed": listed, "announce": announce })),
        )
    }

    pub fn relay_usage(&self, access_token: &str) -> Result<RelayUsage> {
        read(
            self.agent
                .get(format!("{}/api/app/usage", self.base))
                .header("Authorization", format!("Bearer {access_token}"))
                .call(),
        )
    }

    pub fn relay_report(&self, access_token: &str, days: u32) -> Result<RelayReport> {
        read(
            self.agent
                .get(format!("{}/api/app/report?days={days}", self.base))
                .header("Authorization", format!("Bearer {access_token}"))
                .call(),
        )
    }

    /// `room_token` identifica quem transmite, para o consumo dessa conexão ser contado
    /// à parte.
    pub fn ice_servers(&self, room_id: &str, room_token: &str) -> Result<Vec<IceServer>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Ice {
            ice_servers: Vec<IceServer>,
        }
        let ice: Ice = read(
            self.agent
                .get(format!("{}/api/ice?room={room_id}", self.base))
                .header("x-peek-token", room_token)
                .call(),
        )?;
        Ok(ice.ice_servers)
    }
}

fn read<T: DeserializeOwned>(result: Result<Response<Body>, ureq::Error>) -> Result<T> {
    let mut response = result.context("não foi possível conectar ao servidor Keep")?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return response.body_mut().read_json().context("resposta inesperada do servidor Keep");
    }
    if status == 401 {
        return Err(Unauthorized.into());
    }
    #[derive(Deserialize)]
    struct Failure {
        error: String,
    }
    match response.body_mut().read_json::<Failure>() {
        Ok(failure) => Err(anyhow!("{}", translate(status, &failure.error))),
        Err(_) => bail!("o servidor Keep respondeu {status}"),
    }
}

/// As mensagens do servidor vêm em inglês.
fn translate(status: u16, message: &str) -> String {
    let known = match status {
        403 if message.starts_with("You cannot stream yet") => {
            "Você ainda não pode transmitir: aceite as regras do servidor no Discord ou espere o castigo terminar."
        }
        403 => "Sua conta não está em um servidor autorizado.",
        404 => "Este servidor Keep ainda não tem esse recurso. Publique a versão nova do Worker.",
        409 => "Entre em um canal de voz do Discord e tente de novo.",
        502 if message.starts_with("The bot could not post") => {
            "O bot não conseguiu publicar o aviso no Discord. Desmarque o aviso para transmitir assim mesmo, ou confira as permissões do bot no canal."
        }
        502 => "Não foi possível falar com o Discord. Tente de novo.",
        503 => "O servidor Keep não está configurado para o app.",
        500 => "O servidor Keep não conseguiu concluir o pedido. Tente de novo.",
        _ => {
            log::warn!("servidor Keep respondeu {status}: {message}");
            return format!("O servidor Keep recusou o pedido (código {status}).");
        }
    };
    known.to_owned()
}

/// Aceita `https`, ou `http` só para o próprio computador (desenvolvimento).
pub fn normalize_url(url: &str) -> Result<String> {
    let url = url.trim().trim_end_matches('/');
    if url.is_empty() {
        bail!("informe o endereço do servidor Keep");
    }
    let url = if url.contains("://") { url.to_owned() } else { format!("https://{url}") };
    let (scheme, rest) = url.split_once("://").context("endereço inválido")?;
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || url.contains(char::is_whitespace) {
        bail!("endereço inválido");
    }
    let host = if authority.starts_with('[') {
        authority.split_inclusive(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    match scheme {
        "https" => Ok(url),
        "http" if local => Ok(url),
        _ => bail!("o servidor precisa usar https"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_https_outside_this_computer() {
        assert_eq!(normalize_url(" keep.example.dev/ ").unwrap(), "https://keep.example.dev");
        assert_eq!(normalize_url("http://localhost:3000").unwrap(), "http://localhost:3000");
        assert!(normalize_url("http://keep.example.dev").is_err());
        assert!(normalize_url("http://localhost@evil.example").is_err());
        assert!(normalize_url("http://localhost.evil.example").is_err());
        assert!(normalize_url("ftp://keep.example").is_err());
        assert!(normalize_url("").is_err());
    }

    #[test]
    fn server_messages_are_shown_in_portuguese() {
        for status in [400, 403, 404, 409, 413, 500, 502, 503] {
            let shown = translate(status, "Something in English.");
            assert!(!shown.contains("English"), "{status}: {shown}");
        }
        assert!(
            translate(502, "The bot could not post in the announcement channel.").contains("bot")
        );
        // Quem está no servidor, mas retido por ele, precisa saber o motivo.
        let held = translate(403, "You cannot stream yet: accept the server rules.");
        assert!(held.contains("regras") && held.contains("castigo"), "{held}");
        assert!(translate(403, "You are not a member.").contains("autorizado"));
    }

    #[test]
    fn reads_the_relay_usage() {
        let usage: RelayUsage = serde_json::from_str(
            r#"{"state":"ok","usedBytes":1200,"limitBytes":750000000000,"windowDays":31}"#,
        )
        .unwrap();
        assert_eq!((usage.state, usage.used_bytes), (RelayState::Ok, Some(1200)));
        let unknown: RelayUsage = serde_json::from_str(
            r#"{"state":"unknown","usedBytes":null,"limitBytes":1,"windowDays":31}"#,
        )
        .unwrap();
        assert_eq!(unknown.used_bytes, None);
        // Um servidor anterior ao relatório não diz quem é o dono.
        assert!(!unknown.owner);
    }

    #[test]
    fn reads_the_report_by_live() {
        let report: RelayReport = serde_json::from_str(
            r#"{"state":"ok","days":7,"totalBytes":30,"unattributedBytes":5,"hosts":[
                {"name":"Ana","bytes":25,"hostBytes":5,"viewerBytes":20,"lives":[
                    {"startedAt":1000,"endedAt":null,"hostBytes":5,"viewerBytes":20}]}]}"#,
        )
        .unwrap();
        assert_eq!((report.state, report.days, report.total_bytes), (RelayState::Ok, 7, 30));
        let live = &report.hosts[0].lives[0];
        assert_eq!((live.started_at, live.ended_at, live.viewer_bytes), (1000, None, 20));
    }

    #[test]
    fn builds_the_socket_url() {
        let server = Server::new("https://keep.example").unwrap();
        assert_eq!(server.host_socket_url("abc123"), "wss://keep.example/ws?room=abc123&role=host");
        assert_eq!(server.lives_socket_url(), "wss://keep.example/api/app/lives");
    }

    #[test]
    fn ice_urls_may_be_one_or_many() {
        let one: IceServer = serde_json::from_str(r#"{"urls":"stun:a"}"#).unwrap();
        let many: IceServer =
            serde_json::from_str(r#"{"urls":["turn:a","turn:b"],"username":"u","credential":"c"}"#)
                .unwrap();
        assert_eq!(one.urls, ["stun:a"]);
        assert_eq!(many.urls.len(), 2);
    }
}
