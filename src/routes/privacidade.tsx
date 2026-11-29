import { createFileRoute } from "@tanstack/react-router";

export const Route = createFileRoute("/privacidade")({
  head: () => ({ meta: [{ title: "Privacidade · keep" }] }),
  component: Privacy
});

function Privacy() {
  return (
    <main className="document">
      <article>
        <h1>Privacidade no Keep</h1>

        <h2>Quem assiste</h2>
        <ul>
          <li>Não é preciso entrar em uma conta.</li>
          <li>O apelido aparece para as pessoas que estão na sala.</li>
          <li>O apelido só fica salvo neste navegador se você marcar a opção de lembrar.</li>
          <li>Um código aleatório fica no navegador para várias abas contarem como uma pessoa.</li>
          <li>O relatório de consumo não identifica nenhum espectador.</li>
        </ul>

        <h2>Quem transmite</h2>
        <ul>
          <li>O nome, a foto e o número da conta do Discord são usados para criar a sala.</li>
          <li>A sala é apagada depois de 30 dias sem uso.</li>
          <li>
            O consumo de retransmissão é registrado por live e ligado a quem transmitiu, separado entre a conexão de quem
            transmite e a soma das conexões de quem assiste. Parte dele depende da rede de quem assiste.
          </li>
          <li>Só o dono deste Keep vê esse relatório.</li>
          <li>O vínculo entre a live e quem transmitiu é apagado em até 32 dias depois do fim dela.</li>
        </ul>

        <h2>Conexão e retransmissão</h2>
        <ul>
          <li>Na conexão direta (P2P), quem transmite e quem assiste podem ver o endereço IP um do outro.</li>
          <li>
            Quando a conexão direta não é usada, o vídeo passa cifrado por um servidor de retransmissão, em geral da
            Cloudflare, que processa os endereços IP para fazer a entrega.
          </li>
          <li>As transmissões não são gravadas pelo Keep.</li>
          <li>
            Os registros técnicos do servidor, na Cloudflare, podem guardar por alguns dias os pedidos feitos a ele,
            incluindo o apelido enviado na entrada.
          </li>
        </ul>
      </article>
    </main>
  );
}
