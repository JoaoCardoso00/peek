# Atualizações do Keep

A partir da 0.1.4, o Keep é um único `keep-portable.exe`. Ele consulta a Release estável ao abrir ou ao clicar em
**Verificar atualizações**. A instalação requer um clique em **Atualizar e reiniciar**.
Transmissões e login nunca são encerrados automaticamente para atualizar.

O pacote só é aplicado após validar `update.json` com `update.sig` (Ed25519) e conferir
o SHA-256 do pacote. A chave pública é fixada no build, não baixada do servidor.
Essa assinatura protege o atualizador; não é Authenticode e não remove o SmartScreen.

## Configuração única, antes da primeira publicação

1. Em um terminal privado, na pasta `app`, execute
   `cargo run --example sign_update -- keygen`.
2. Guarde a chave privada num backup seguro. Não coloque a saída em issue, commit
   nem conversa pública.
3. No GitHub, **Settings → Secrets and variables → Actions**, cadastre:
   - Secret `KEEP_UPDATE_SIGNING_KEY`: valor privado gerado.
   - Variable `KEEP_UPDATE_PUBLIC_KEY`: valor público gerado.
4. Mantenha essa chave entre versões. Trocá-la sem uma versão de transição impede
   os clientes existentes de verificar os novos pacotes.

O workflow recusa publicar tags sem a chave pública e exige a chave privada para
assinar. Pull requests nunca recebem a chave privada.

## Aplicação e recuperação

O próprio Keep faz a troca, sem scripts nem processos ocultos:

1. grava o download conferido em `.keep-update/`, ao lado do executável;
2. renomeia o executável aberto para `.keep-update/previous.exe` (o Windows permite) e
   põe o novo no lugar, com o mesmo nome que o arquivo tinha;
3. abre a versão nova com `--keep-update-ack` e espera até 45 segundos pela confirmação;
4. com a confirmação, o processo antigo fecha e a versão nova apaga a pasta; sem ela,
   a versão anterior volta ao lugar e continua aberta, mostrando o erro.

- Um arquivo de trava impede que outra janela apague uma atualização em andamento.
  Sobras de tentativas interrompidas são limpas ao abrir o app.
- Se uma queda de energia acontecer entre as duas renomeações, abra
  `.keep-update/previous.exe` e copie-o de volta.
- São necessários espaço e permissão de escrita na pasta do app. `%APPDATA%\Keep` não é
  alterada.
- Downloads são limitados a 128 MiB. Falhas na preparação não fecham o app.

A 0.1.4 ainda usa um script do PowerShell para chegar à versão seguinte; a confirmação
continua compatível com ele.
## Validação antes de publicar

Os testes automáticos trocam um executável em uso por programas mínimos (sucesso, versão
nova que falha ou trava, arquivo inválido e atualização concorrente).
Em mudanças no atualizador, valide também no Windows: caminho com espaços e acentos,
pendrive, rede interrompida, assinatura inválida, pasta sem escrita e transmissão ou
login em andamento.

Versões anteriores à 0.1.4 procuram o instalador ou o ZIP e não conseguem se atualizar
para este formato: baixe o `keep-portable.exe` manualmente uma vez.
