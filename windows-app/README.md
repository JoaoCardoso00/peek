<p align="center"><img src="design/keep-logo.svg" width="360" alt="Keep"></p>

<p align="center">
  Transmita a sua tela escolhendo <strong>quais programas são ouvidos</strong>.<br>
  Quem assiste usa só o navegador; apenas quem transmite abre o app.
</p>

<p align="center">
  <a href="https://github.com/lendasumida/keep-app/releases/latest/download/keep-portable.exe"><strong>Baixar o keep-portable.exe</strong></a>
</p>

## Como usar

1. Abra o `keep-portable.exe`. Não há instalação.
2. Clique em **Entrar com Discord**. O Keep lê apenas o seu nome e a sua foto.
3. Escolha a **Tela** e o **Áudio**. Para transmitir, sua conta precisa participar do servidor do Discord; não é preciso estar em um canal de voz.
4. Clique em **Iniciar transmissão**. O link é copiado e o bot avisa no canal de texto do servidor. Para não avisar, desmarque **Avisar no chat do Discord**.

Enquanto o app não tiver assinatura digital, o Windows pode mostrar um aviso (**Mais informações → Executar assim mesmo**) e o antivírus pode marcá-lo por engano. Baixe somente desta página.

## Recursos

**Imagem**
- Monitor ou janela, em 720p, 1080p ou original, a 30 ou 60 fps. Dá para trocar de tela durante a transmissão. Janelas minimizadas aparecem na lista; até você restaurá-las, quem assiste vê uma tela preta.
- **Esticada (16:9)** para jogos em 4:3 ou 5:4: quem assiste vê a tela cheia, como quem joga.
- Codificação pela placa de vídeo (NVIDIA, AMD ou Intel). Sem ela, usa o processador em até 720p30.

**Áudio**
- Só os programas marcados, tudo menos um, o computador inteiro ou nenhum. Em "tudo menos um", se não der para deixar o app inteiro de fora (por exemplo, aberto em cópias separadas), o som do computador deixa de ser transmitido e o Keep avisa. Os programas são conferidos a cada 1,5 segundo, então um app aberto durante a transmissão ainda pode ser ouvido por um instante.
- Microfone opcional e volume da transmissão de 0 a 300%, sem mudar o som que você ouve.

**Durante o jogo**
- Atalho para iniciar e parar, **Ctrl+Shift+F9** por padrão. Troque em **Configurações → Atalho e janela**.
- Ícone na bandeja, com opção de minimizar para ela.
- O jogo tem prioridade quando o computador está no limite.
- Aviso quando a imagem está preta ou a janela está minimizada.

**Discord**
- Aviso da transmissão em um canal fixo do servidor, que pode ser desligado antes de iniciar.
- Consumo da retransmissão por live e por quem transmitiu, em Configurações, visível só para o dono do bot.
- Barra lateral com quem está ao vivo nos seus servidores. O nome aparece ao passar o mouse; o clique abre a transmissão. Sem ninguém ao vivo, ela mostra um sinal apagado.
- Status no seu perfil enquanto transmite, com botão **Assistir** opcional.
- Você pode ficar fora da lista e desligar o status.

**Atualização**
- Quando sai uma versão nova, **Atualizar e reiniciar** faz tudo dentro do app.

## Requisitos

| | |
|---|---|
| Sistema | Windows 10 1903 ou mais novo, 64 bits |
| Som por programa | Windows 10 2004 ou Windows 11; antes disso, só o som do computador inteiro |
| Internet | Até 8 Mbps de envio por pessoa (ajustável de 1,5 a 20), no máximo 32 Mbps no total. Com alguém assistindo pela retransmissão, o vídeo fica em até 8 Mbps |
| Espectadores | Até 10 por sala |
| Edições "N" do Windows | Precisam do Media Feature Pack |

Se o Windows perguntar sobre o firewall na primeira transmissão, permita: é a conexão direta com quem assiste.

## Privacidade e arquivos

- O vídeo e o som vão direto para quem assiste. Quando a conexão direta não é possível, passam pela retransmissão da Cloudflare; o quanto resta dela aparece nas Configurações.
- O servidor recebe o necessário para o login, a sala e a lista de quem está ao vivo.
- O consumo de retransmissão de cada live fica ligado a quem transmitiu por até 32 dias; quem assiste não é identificado. O aviso completo está em `/privacidade`, no servidor.
- O Keep **não grava** as transmissões.
- Configurações, sessão (cifrada pelo Windows) e registro ficam em `%APPDATA%\Keep`.
- **Para remover:** apague o `keep-portable.exe` e essa pasta.

---

## Para desenvolvedores

### Compilar

Precisa do [Rust](https://rustup.rs) e das Ferramentas de Build do Visual Studio 2022 (carga "Desenvolvimento para desktop com C++"), com o CMake no `PATH`.

```powershell
cd app
$env:KEEP_SERVER_URL = "https://seu-keep.workers.dev"
cargo test
cargo build --release      # target\release\keep.exe
```

### Publicar uma versão

1. Uma única vez: crie no GitHub a variável `KEEP_SERVER_URL` e as chaves de [atualização](design/UPDATES.md).
2. Mude a versão em `app/Cargo.toml`, rode `cargo build` e faça o commit, incluindo o `Cargo.lock`.
3. Envie a tag: `git tag v1.2.3` e `git push origin v1.2.3`.

O GitHub Actions testa, compila e publica o `keep-portable.exe`.

### Servidor

O app depende do Worker do Keep (projeto separado):

- rotas `/api/app/oauth`, `/rooms`, `/usage`, `/report` e `/lives`;
- redirect `http://127.0.0.1:53682/callback` no portal do Discord;
- variáveis `DISCORD_APPLICATION_ID`, `DISCORD_CLIENT_SECRET`, `DISCORD_BOT_TOKEN` e `DISCORD_GUILD_IDS`.

Nenhum segredo fica no app nem neste repositório.

### Como funciona

| Parte | Implementação |
|---|---|
| Tela | Windows.Graphics.Capture, redimensionada na placa de vídeo |
| Vídeo | H.264 pelo Media Foundation |
| Áudio | WASAPI *process loopback*, mixer próprio e Opus |
| Transporte | WebRTC (`webrtc-rs`) |
| Interface | `egui` |

Um único vídeo é codificado para todos: um espectador com conexão ruim reduz a qualidade geral, até o piso de 1,2 Mbps. Do mesmo modo, enquanto o par ICE em uso de qualquer espectador conectado passar por um relay TURN, o vídeo de todos tem teto de 8.000 kbps (só o vídeo; áudio, protocolos e reenvios vão além); sem relay, volta a subir aos poucos até o limite escolhido. O relay TURN do lado de quem transmite funciona só por UDP. A pasta `app/vendor` tem uma [correção para o Windows](app/vendor/webrtc-ice/KEEP.md) na biblioteca de rede.

### Diagnóstico

O registro da última execução fica em `%APPDATA%\Keep\keep.log`.

```powershell
cargo run --example audio_probe                              # programas com som
cargo run --example audio_probe -- chrome.exe 5 teste.wav    # grava 5 s de um deles
cargo run --release --example host_test -- http://localhost:5173 test 60   # transmite um padrão de teste
cargo run --release --example video_bench -- still --audio --threads       # custo do vídeo
```

Outros arquivos: `scripts\third-party-licenses.ps1` (rode ao mudar dependências), `design\build.mjs` e `scripts\make-icon.ps1` (logotipo e ícone).

## Licença

[MIT](LICENSE). As licenças das bibliotecas ficam no app, em **Configurações → Sobre → Licenças**.
