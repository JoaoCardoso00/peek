# webrtc-ice 0.17.3 (cópia ajustada)

Origem: crates.io, `webrtc-ice` 0.17.3, licença MIT OU Apache-2.0 (arquivos nesta pasta).

Única mudança no código, em `src/agent/agent_internal.rs` (procure por `keep-app`): no
Windows, a leitura de um soquete UDP falha depois que um envio anterior gera um erro ICMP
(porta fechada). A biblioteca encerrava a leitura de vez e a conexão nunca se completava, o
que impedia o Firefox de assistir. Agora esses erros são ignorados. Os exemplos foram
removidos do `Cargo.toml`.

O teste `tests/closed_port.rs` cobre o caso. Ao atualizar o `webrtc`, remova esta pasta e o
`[patch.crates-io]` se o teste passar sem eles.
