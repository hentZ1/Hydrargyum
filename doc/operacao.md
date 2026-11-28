# Operação, ajustes e solução de problemas

Este é o guia prático para compilar, testar e operar o Hydrargyum. O projeto tem
dois binários e uma interface desktop:

- `hydrargyum`: cliente de chamada P2P em malha completa (2 a 8 participantes);
- `rendezvous`: servidor WebSocket mínimo de sinalização;
- app Tauri em `src-tauri`, com frontend estático em `ui`: interface para entrar
  na chamada, iniciar um Rendezvous local e acompanhar o status/participantes.

O áudio continua sendo capturado, codificado, decodificado e reproduzido pelos
módulos locais. A rede só transporta pacotes Opus entre os peers; o servidor
Rendezvous nunca vê mídia. Para a visão de arquitetura, veja
[Arquitetura](arquitetura.md).

## Pré-requisitos

- Rust com edition 2024 (toolchain recente).
- Node.js/npm para o CLI do Tauri (o frontend é HTML/CSS/JS estático, sem
  bundler).
- Linux, macOS ou Windows com áudio funcional para chamadas com som.
- No Linux, o `cpal` usa o host padrão disponível (por exemplo, PipeWire/ALSA). O
  dispositivo padrão precisa suportar 48 kHz mono.
- Para a interface Tauri no Linux, as dependências de sistema do Tauri v2
  (WebKitGTK 4.1, GTK3 e librsvg; no Arch, por exemplo, `webkit2gtk-4.1`,
  `gtk3` e `librsvg`). Consulte a documentação do Tauri para a sua distro.
- Conectividade TCP até o Rendezvous (porta 9000 no modo do host, ou 443 atrás
  de proxy no modo externo) e UDP entre os peers. STUN é usado por padrão;
  redes simétricas ou CGNAT exigem TURN.
- O cliente exige `wss://`. No modo externo ele confia nas CAs públicas do
  `webpki-roots`; no modo padrão da UI o host gera um certificado autoassinado
  e o convidado confia na impressão digital fixada no convite.
- Para testes locais, nenhuma placa de som é necessária com `--no-audio`.

Dependências principais (veja `Cargo.toml`):

| Crate | Versão | Papel |
|---|---|---|
| `cpal` | 0.18.2 | Entrada/saída de hardware |
| `opus` | 0.4.0 | Codec de voz |
| `neteq` | 0.9.1, sem feature `native` | Jitter buffer e mixagem |
| `ringbuf` | 0.5.1 | Ring buffers SPSC |
| `rtc` | 0.21.0 | PeerConnection, SDP, ICE e RTP/SRTP |
| `webrtc` | 0.21.0 | Tipos e tracks WebRTC |
| `tokio` | 1.54.1 | Runtime assíncrono |
| `tokio-tungstenite` | 0.30.0 | WebSocket do Rendezvous, com TLS para `wss://` |
| `rustls` | 0.23 | TLS do cliente (`ring` e TLS 1.2) |
| `serde` / `serde_json` | 1.0 | Protocolo de sinalização e controle |
| `clap` | 4.6 | CLI dos dois binários |
| `env_logger` | 0.11 | Logging dos binários e da interface |
| `thiserror` / `anyhow` | 2.0 / 1.0 | Erros tipados e contexto da CLI |
| `uuid` | 1.26 | `PeerId` |
| `tauri` / `tauri-build` | 2.12 / 2.7 | App desktop e build script |
| `@tauri-apps/cli` | 2.x | CLI de desenvolvimento/build do Tauri |

## Compilar e testar

```bash
cargo build --workspace
cargo test --workspace
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
```

`cargo build --workspace` produz:

- `target/debug/hydrargyum`;
- `target/debug/rendezvous`.

Para a interface desktop, o CLI do Tauri fica em `node_modules`:

```bash
npm install
npm run tauri dev       # desenvolvimento
npm run tauri build     # binário e pacotes de distribuição
```

O app Tauri é um pacote Cargo separado em `src-tauri`; ele usa a biblioteca do
projeto por path e grava artefatos em `src-tauri/target`. Para verificar apenas a
compilação da interface:

```bash
cargo check -p hydrargyum-desktop
cargo clippy -p hydrargyum-desktop --all-targets -- -D warnings
```

O `cargo test --workspace` padrão roda 40 testes ativos e ignora 1 teste de hardware:

- 24 testes unitários da biblioteca (roster, eleição, protocolo, constantes,
  configuração de TURN e exigência de `wss://`);
- 3 de codec;
- 1 de NetEq;
- 1 de receiver;
- 4 de stream;
- 6 de integração de rede (`tests/network_tests.rs`);
- 1 de mídia direta (`tests/mesh_media_tests.rs`);
- 1 de hardware ignorado.

Nenhum teste de rede abre microfone ou alto-falante.

## Executando uma chamada

### 1. Publique o Rendezvous com TLS

O binário escuta WebSocket em `127.0.0.1:9000` por padrão:

```bash
cargo run -p hydrargyum --bin rendezvous -- --bind 127.0.0.1:9000
```

Em builds de release o cliente só aceita `wss://`; em debug, `ws://` é aceito
apenas para loopback/LAN (útil para testar a UI contra um Rendezvous local).
Em produção, mantenha o Rendezvous atrás de um proxy reverso com certificado
público e não exponha a porta 9000. O guia completo está em
[Implantação de referência](../deploy/README.md).

### 1b. Sinalizador iniciado pelo próprio host (padrão na UI)

Sem nenhuma variável, o app do host sobe um Rendezvous **com TLS autoassinado**
em `HYDRARGYUM_HOST_BIND` (padrão `0.0.0.0:9000`) e anuncia o IP da LAN em
debug. O certificado é gerado a cada chamada e sua impressão digital viaja no
convite (formato v2); o convidado confia apenas nesse certificado, sem CA externa.

```bash
cargo run
```

Para definir o endereço anunciado (obrigatoriamente `wss://`), use:

```bash
HYDRARGYUM_ADVERTISE_URL='wss://host.exemplo.com' cargo run
```

A URL precisa chegar até a máquina do host (porta encaminhada ou túnel TCP), mas
o TLS é terminado pelo próprio app: o certificado fixado no convite é o do app.
Um proxy HTTP/Caddy que termine TLS apresentaria outro certificado e quebraria
a fixação. O convidado não configura nada: cola o convite e entra na sala.

As variáveis `HYDRARGYUM_TURN_URL` e `HYDRARGYUM_TURN_SECRET` também valem para
o Rendezvous embutido e são entregues aos clientes na configuração de ICE.

### 2. Inicie de 2 a 8 clientes

Em terminais separados, informe a URL pública `wss://`:

```bash
cargo run -p hydrargyum --bin hydrargyum -- \
  --server wss://rendezvous.exemplo.com \
  --room teste \
  --name Alice

cargo run -p hydrargyum --bin hydrargyum -- \
  --server wss://rendezvous.exemplo.com \
  --room teste \
  --name Bob
```

O primeiro cliente encontra a sala vazia e se torna host. Os seguintes pedem
admissão ao host. Use `Ctrl-C` para sair; o host faz transferência graciosa para
o participante vivo mais antigo.

Para testar sem placa de som (CI, servidor ou depuração):

```bash
cargo run -p hydrargyum --bin hydrargyum -- \
  --server wss://rendezvous.exemplo.com \
  --room teste \
  --name Headless \
  --no-audio
```

### Opções do cliente

| Opção | Padrão | Efeito |
|---|---|---|
| `--server` | obrigatório | URL `wss://` do Rendezvous |
| `--room` | `geral` | Nome lógico da sala |
| `--name` | `Hydrargyum` | Nome exibido aos demais |
| `--no-audio` | desligado | Não abre microfone/alto-falante |
| `--turn` | vazio | URL do TURN (`turn:...` ou `turns:...`) |
| `--turn-user` | vazio | Usuário do TURN; exige `--turn` |
| `--turn-password` | vazio | Senha do TURN; prefira `HYDRARGYUM_TURN_PASSWORD` |

Exemplo com TURN:

```bash
HYDRARGYUM_TURN_PASSWORD='senha-forte' cargo run -p hydrargyum --bin hydrargyum -- \
  --server wss://rendezvous.exemplo.com \
  --turn 'turn:turn.exemplo.com:3478?transport=udp' \
  --turn-user hydrargyum \
  --name Alice
```

A senha passada em `--turn-password` aparece na lista de processos do sistema;
prefira a variável de ambiente. O TURN é adicionado ao STUN padrão e usado como
fallback quando a conexão direta não funciona. Ainda não há opção de relay
obrigatório na CLI.

### Opções do servidor

| Opção | Padrão | Efeito |
|---|---|---|
| `--bind` | `127.0.0.1:9000` | Endereço TCP do WebSocket |

### Interface desktop (Tauri)

```bash
npm install
npm run tauri dev
```

Na janela:

1. Informe a URL `wss://` de um Rendezvous publicado atrás de um proxy com TLS.
2. Preencha a sala e o nome. Para testar sem placa de som, desmarque
   **Usar microfone e alto-falante**.
3. Se a rede exigir relay, abra **Configuração TURN (opcional)** e informe a URL,
   o usuário e a senha do TURN. Os campos ficam desabilitados durante a chamada.
4. Clique em **Entrar na chamada**. O painel mostra estado, peer local,
   participante, host, total de participantes, links conectados e áudio.
5. **Sair** encerra a sessão; se você for o host, a transferência para o membro
   vivo mais antigo é feita antes de fechar.

A interface não inicia servidor local, não oferece modo loopback e rejeita
`ws://`. O Rendezvous precisa estar acessível por `wss://`; para publicá-lo,
siga [Implantação de referência](../deploy/README.md).

O app usa `CallSession` e `SessionStatus` da biblioteca. O frontend fica em `ui`
(HTML/CSS/JS estático) e a ponte Rust em `src-tauri/src/lib.rs`; o núcleo de
áudio não foi alterado.

### Chamada pela internet (wss + TURN)

Para duas pessoas em redes diferentes, o caminho de produção é:

1. Publicar o Rendezvous atrás de TLS em um domínio, por exemplo
   `wss://rendezvous.exemplo.com`. O proxy reverso (Caddy/Nginx) termina o TLS e
   encaminha WebSocket para `127.0.0.1:9000`.
2. Instalar um servidor TURN com credenciais de longo prazo, por exemplo
   `turn:turn.exemplo.com:3478?transport=udp` e, opcionalmente,
   `turns:turn.exemplo.com:5349?transport=tcp`.
3. No cliente, usar a URL `wss://` e preencher a seção TURN da interface ou as
   opções `--turn`, `--turn-user` e `HYDRARGYUM_TURN_PASSWORD`.

O TURN transporta a mídia quando o NAT impede a conexão direta. A sinalização
continua indo pelo Rendezvous; o servidor Rendezvous nunca vê os pacotes Opus.
O guia passo a passo, com Caddy, coturn, systemd e firewall, está em
[Implantação de referência](../deploy/README.md).

Uma VPN mesh (Tailscale/ZeroTier) pode fornecer o caminho de rede, mas o campo
de servidor continua exigindo uma URL `wss://` válida. Ela não substitui o TURN
em redes onde a VPN não é permitida.

## O que observar

Com `RUST_LOG=hydrargyum=debug`, os logs mostram:

- registro no Rendezvous e admissão (`entrada aceita como participante ...`);
- criação de links e mudanças de estado da `RTCPeerConnection`;
- heartbeats e timeout de host;
- transferência graciosa (`transferindo host ...`) ou eleição
  (`assumindo como host no epoch ...`);
- rejeição do nono participante (`sala cheia`).

Nos testes e na interface, `CallSession::status_receiver()` expõe `SessionStatus`
com `roster`, `host_id`, `participant_id`, `connected_peers`, `admitted` e
`audio_enabled`. A interface Tauri escuta as mudanças e atualiza o painel sem
consultar o loop da sessão.

## Testes de integração de rede

```bash
# Malha, admissão, capacidade e failover
cargo test -p hydrargyum --test network_tests -- --nocapture

# Opus direto por uma TrackLocalStaticSample
cargo test -p hydrargyum --test mesh_media_tests -- --nocapture
```

`tests/network_tests.rs` sobe um `RendezvousServer` em memória e sessões sem
áudio. O Rendezvous efêmero fala `ws://` no loopback; os testes usam o bypass
interno `allow_insecure_transport`, que não é exposto pela CLI nem pela
interface. Ele cobre:

1. dois peers estabelecem a malha e desconectam graciosamente;
2. entradas simultâneas convergem sem split-brain;
3. oito peers formam 28 links diretos (7 por peer);
4. o nono peer recebe `RoomFull`;
5. a queda abrupta do host elege o membro vivo mais antigo;
6. o timeout de heartbeat dispara a eleição mesmo sem `PeerLeft`;
7. o host que sai graciosamente transfere para o mais antigo.

O teste de failover por heartbeat configura `peer_timeout` de 2 s para rodar
rápido. O padrão de produção é 3,5 s.

## Integrando a biblioteca

O binário usa `CallSession` e `AudioBridge`. Se você precisar montar o pipeline
manualmente, os passos continuam os mesmos.

### 1. Criar os ring buffers

```rust
use hydrargyum::modules::audio_io::ring_buff::ring_buffer;

// 4800 samples = 100 ms a 48 kHz.
let (capture_producer, capture_consumer) = ring_buffer(4800);
let (playback_producer, playback_consumer) = ring_buffer(4800);
```

Escolha o tamanho conforme a latência desejada. Rings maiores toleram mais
atraso, mas aumentam a latência. O `AudioBridge` do binário usa 48.000 samples
(1 s) em cada lado.

### 2. Criar os streams

```rust
use cpal::traits::StreamTrait;
use hydrargyum::modules::audio_io::stream::{
    input_stream_builder,
    output_stream_builder,
};

let input_stream = input_stream_builder(capture_producer)?;
let output_stream = output_stream_builder(playback_consumer)?;

input_stream.play()?;
output_stream.play()?;
```

Mantenha `input_stream` e `output_stream` vivos. Criar não inicia; `play()`
inicia.

### 3. Criar o encoder

```rust
use hydrargyum::modules::audio_dsp::codec::AudioEncoder;

let mut encoder = AudioEncoder::new(capture_consumer)?;
```

O encoder descarta o primeiro segundo de captura (warmup).

### 4. Criar o receiver

```rust
use hydrargyum::modules::audio_dsp::jitter_buffer::AudioReceiver;

let receiver = AudioReceiver::spawn(playback_producer)?;
let handle = receiver.handle();
```

Mantenha `receiver` vivo. O `handle` pode ser clonado e enviado à sessão.

### 5. Enviar pela malha

```rust
loop {
    for packet in encoder.process()? {
        // `CallSession` usa internamente:
        // mesh.broadcast_audio(&packet).await;
        let _ = packet;
    }
    std::thread::sleep(std::time::Duration::from_millis(10));
}
```

`process()` devolve zero ou mais pacotes. Se a thread atrasar, ele pode devolver
vários de uma vez.

### 6. Receber da malha

Quando chegar um pacote RTP de um participante:

```rust
use hydrargyum::modules::{
    audio_dsp::jitter_buffer::make_audio_packet,
    audio_types::OPUS_PAYLOAD_TYPE,
};

let packet = make_audio_packet(
    sequence_number,
    timestamp,
    ssrc,
    OPUS_PAYLOAD_TYPE,
    marker,
    opus_payload,
);

if !handle.push_packet(participant_id, packet) {
    // Fila cheia ou receiver derrubado; o pacote foi descartado.
}
```

Quando o participante sair:

```rust
handle.leave(participant_id);
```

### 7. Encerrar

- Dropa `receiver` para parar a thread e fazer `join`.
- Dropa os streams para parar captura/reprodução.
- Dropa o encoder.
- Encerra a sessão com `ShutdownHandle::request()` e aguarda `CallSession::run`.

## Ajustes e o que cada um afeta

### Configuração da sessão e do transporte

| Item | Onde | Padrão | Efeito |
|---|---|---|---|
| `max_participants` | `TransportConfig` | 8 | Limite rígido da sala |
| `heartbeat_interval` | `TransportConfig` | 1 s | Frequência dos heartbeats |
| `peer_timeout` | `TransportConfig` | 3.500 ms | Tempo até declarar host/peer morto; precisa ser > 3.000 ms |
| `ice_servers` | `TransportConfig` | STUN Cloudflare + TURN opcional | Descoberta e relay; vazio nos testes de loopback |
| `udp_bind` | `TransportConfig` | `0.0.0.0:0` | Endereço local para ICE |
| `join_timeout` | `SessionConfig` | 20 s | Tempo máximo esperando admissão |
| `signaling_timeout` | `SessionConfig` | 5 s | Tempo para o `Registered` inicial |
| `SWEEP_INTERVAL` | `call_session` | 250 ms | Varredura de timeouts |
| `JOIN_RETRY_INTERVAL` | `call_session` | 1 s | Repetição do `JoinRequest` |
| `CLAIM_RETRY_INTERVAL` | `call_session` | 2 s | Repetição de um claim de host |
| `NEW_PEER_GRACE` | `call_session::host` | 10 s | Carência para o primeiro heartbeat |
| `MAX_PENDING_SIGNALS` | `call_session` | 64 | SDP/ICE bufferizados antes da admissão |

### Constantes de protocolo (`audio_types`)

| Constante | Onde mexer | Efeito |
|---|---|---|
| `SAMPLE_RATE` | `audio_types/mod.rs` | Muda taxa de Opus, NetEq, `cpal` e timestamps |
| `FRAME_MS` | `audio_types/mod.rs` | Muda duração do pacote, `FRAME_SIZE` e taxa de pacotes |
| `FRAME_SIZE` | derivado | Não editar diretamente; é calculado |
| `OPUS_PAYLOAD_TYPE` | `audio_types/mod.rs` | Precisa bater com `TransportConfig::opus_parameters` |

### `audio_io`

| Item | Onde | Efeito |
|---|---|---|
| `channels` | `AUDIO_CONFIG` | Hoje 1; mudar exige suporte em Opus/NetEq/mixagem |
| `buffer_size` | `AUDIO_CONFIG` | `BufferSize::Default` deixa o `cpal` escolher |
| Tamanho do ring | chamador de `ring_buffer` | Latência e tolerância a atraso |
| `fill_underrun` | `stream.rs` | Preenche underrun com zero; não aumenta o buffer |

### `codec`

| Item | Onde | Efeito |
|---|---|---|
| `WARMUP_SAMPLES` | `codec.rs` | Quanto áudio inicial é descartado; hoje 1 s |
| `READ_CHUNK` | `codec.rs` | Tamanho da leitura do ring; hoje 1024 |
| `MAX_PACKET` | `codec.rs` | Buffer de saída do Opus; hoje 4000 bytes |
| `Application::Voip` | `codec.rs` | Modo de voz do Opus |

### `jitter_buffer`

| Item | Onde | Efeito |
|---|---|---|
| `TARGET_FILL_MS` | `jitter_buffer.rs` | Alvo do ring de reprodução; mais = mais latência/tolerância |
| `MAX_DELAY_MS` | `jitter_buffer.rs` | Atraso máximo do NetEq; mais = mais tolerância a jitter |
| `COMMAND_QUEUE_CAPACITY` | `jitter_buffer.rs` | Rajadas de pacotes antes de descartar |
| `IDLE_SLEEP` | `jitter_buffer.rs` | CPU vs. latência de polling |
| `MAX_OPUS_FRAME_MS` | `jitter_buffer.rs` | Maior frame que o decoder aceita |
| `OUT_FRAME_SAMPLES` | derivado de `SAMPLE_RATE` | Frame de saída de 10 ms |

## Solução de problemas

### `Connection refused` ao entrar

- O binário `rendezvous` está rodando?
- O `--server` aponta para o endereço e porta corretos?
- Firewall libera TCP na porta do Rendezvous?
- Em outra máquina, o servidor foi iniciado com `--bind 0.0.0.0:9000`?
- Com `wss://`, o proxy reverso está no ar e encaminha WebSocket para o
  Rendezvous? Teste `curl -I https://seu-dominio` e confira os logs do Caddy/Nginx.

### Falha de TLS em `wss://`

- O certificado é válido para o nome exato usado na URL e foi emitido por uma CA
  pública? O cliente usa `webpki-roots`, não um certificado autoassinado.
- O proxy está configurado para WebSocket (`Upgrade`/`Connection`) e para o mesmo
  domínio do certificado?
- Em redes com inspeção TLS, pode ser necessário instalar a CA corporativa no
  sistema e recompilar com `rustls-tls-native-roots`; o build padrão usa as raízes
  públicas.
- Erros como `tls handshake eof` normalmente indicam que o servidor encerrou a
  conexão; confira o proxy, a versão de TLS e o nome do host.

### TURN não funciona

- A URL começa com `turn:` ou `turns:`? Use `?transport=udp` ou
  `?transport=tcp` quando precisar fixar o transporte.
- Usuário e senha são os mesmos configurados no coturn? A senha não pode ficar
  vazia.
- No servidor, as portas 3478/TCP-UDP e a faixa de relay UDP
  (`49152-65535` por padrão) estão liberadas? `turns:` também exige 5349/TCP.
- O `external-ip` do coturn aponta para o IP público correto?
- Nos logs do cliente, procure candidatos `relay`. Sem TURN configurado, só
  aparecem candidatos `host`/`srflx`.
- Se o TURN estiver atrás de NAT, o servidor precisa de IP público ou de
  `external-ip`/port forwarding corretos; TURN não funciona atrás de NAT sem
  essas regras.

### `JoinTimeout`

- A sala tem participantes, mas nenhum host respondeu. O host pode estar em
  eleição; aguarde o timeout de 3,5 s ou reinicie a sala.
- O Rendezvous entrega `PeerJoined`, mas a mensagem de admissão pode ter sido
  perdida. O cliente repete o `JoinRequest` a cada 1 s; verifique os logs.
- Se todos os participantes saíram e o servidor ainda tem sockets antigos,
  reinicie o Rendezvous para limpar as salas em memória.

### `JoinRejected(RoomFull)`

A sala já tem 8 participantes, incluindo o host. O nono é recusado por regra de
capacidade. Não há fila de espera.

### A janela Tauri não abre ou fica em branco

- Rode `npm install` antes de `npm run tauri dev`.
- Confira as dependências de sistema do Tauri v2 para a sua distro (WebKitGTK
  4.1, GTK3 e librsvg no Linux).
- Em servidor sem GPU/compositor, WebKit pode precisar de renderização por
  software. Em ambiente de teste, use
  `WEBKIT_DISABLE_COMPOSITING_MODE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1`.
- Veja o terminal do `npm run tauri dev`: erros de build ou de WebKit aparecem
  ali, não no painel da interface.

### A interface não captura áudio

- O checkbox **Usar microfone e alto-falante** está marcado?
- O sistema concedeu permissão de microfone ao app? Em Flatpak/Snap, verifique
  também as permissões do sandbox.
- O dispositivo padrão suporta 48 kHz mono? Veja a seção
  `NoInputDevice` / `NoOutputDevice`.
- Para testar a rede sem áudio, desmarque o checkbox.

### Não sai áudio local

1. O cliente foi iniciado sem `--no-audio`?
2. O microfone e o alto-falante padrão existem e suportam 48 kHz mono?
3. O `AudioEncoder` passou do warmup de 1 segundo?
4. O teste de hardware passa? Veja abaixo.
5. Os logs mostram erros de `AudioBridge`/`AudioError`?

### Não chega áudio de outro peer

1. O link aparece em `connected_peers` ou nos logs de estado `Connected`?
2. Os dois peers estão na mesma sala e no mesmo Rendezvous?
3. A URL do Rendezvous começa com `wss://` e o proxy encaminha WebSocket? O
   cliente rejeita `ws://` antes de tentar conectar.
4. Firewall/NAT liberam UDP entre os peers? STUN descobre o endereço público,
   mas NAT simétrico, CGNAT ou firewall restritivo exige TURN configurado.
5. O TURN está com URL, usuário e senha corretos, e as portas de relay estão
   liberadas no servidor? Veja a seção de TURN acima.
6. O payload type é 111 e o timestamp avança 960 por pacote de 20 ms?
7. `push_packet` está retornando `true`?
8. O ring de reprodução está recebendo frames? O receiver só escreve se houver
   participantes e espaço.

### Áudio de um lado só

- Um dos links pode ter ICE incompleto; confira os logs de candidatos e de
  `ConnectionStateChanged`.
- NAT/firewall assimétrico pode bloquear uma direção. Configure TURN e confira
  nos logs se há candidato `relay`; o TURN é fallback, não força todo o tráfego.
- O peer pode ter entrado no roster sem DataChannel pronto; aguarde a carência de
  10 s e o próximo heartbeat.

### Failover demora ou não acontece

- O padrão exige 3,5 s sem heartbeat, mais até 250 ms de varredura.
- Verifique se o DataChannel `hydrargyum.ctrl` abriu nos links. Sem ele, não há
  heartbeat.
- Em partição de rede, dois lados podem eleger hosts diferentes. Quando a rede
  volta, o maior `epoch` vence; o MVP não tem consenso para evitar split-brain
  durante a partição.
- O teste `timeout_de_heartbeat_dispara_eleicao_sem_peerleft` cobre o caminho
  sem `PeerLeft`; ele usa 2 s para acelerar.

### Estalos, cortes ou silêncios

- Underrun na saída: o ring de reprodução esvaziou. Aumente o ring ou
  `TARGET_FILL_MS`, ou reduza a carga da CPU.
- Ring de captura cheio: o encoder não está consumindo rápido o suficiente.
  Aumente o ring ou chame `process()` com mais frequência.
- Fila de comandos cheia: `push_packet` retorna `false`. A rede pode estar
  entregando rápido demais ou a thread do receiver está travada.
- Em malha completa, o upload de cada peer cresce com o número de participantes.
  Wi-Fi ou links assimétricos podem saturar com 5 a 8 pessoas.
- `IDLE_SLEEP` de 2 ms adiciona latência de polling; diminuir pode ajudar, mas
  aumenta CPU.

### `NoInputDevice` / `NoOutputDevice`

Não há dispositivo padrão. Verifique o sistema:

```bash
# Linux: liste dispositivos de áudio (exemplo com PipeWire/PulseAudio)
pactl list short sources
pactl list short sinks
```

Depois configure o padrão no sistema. O código não escolhe dispositivo e não tem
fallback automático. Para operar sem áudio, use `--no-audio`.

### `AudioError::Stream`

O dispositivo existe, mas não aceitou a configuração fixa (48 kHz mono) ou o
stream falhou. Verifique se o dispositivo suporta 48 kHz mono.

### Teste de hardware falha

```bash
cargo test -p hydrargyum --test hardware_tests -- --ignored --nocapture
```

- O microfone padrão está correto?
- Permissão de microfone concedida?
- O dispositivo suporta 48 kHz mono?
- O ambiente estava silencioso na fase de silêncio?
- Você falou durante a fase de voz?
- A contagem de amostras ficou fora de 90%–110%? Pode ser problema de
  driver/relógio.

### `push_packet` sempre `false`

- O `AudioReceiver` foi dropado? O canal fica desconectado.
- A fila de 64 comandos encheu? A thread do receiver pode estar travada ou lenta.
- Verifique se `receiver` está vivo e se a thread não entrou em pânico.

## Logging

Os dois binários e o app Tauri inicializam `env_logger` com nível padrão `info`.
No app Tauri, os logs detalhados aparecem no terminal do `npm run tauri dev`; o
painel **Registro** mostra os eventos de alto nível da interface. Para depurar:

```bash
RUST_LOG=hydrargyum=debug cargo run -p hydrargyum --bin hydrargyum -- \
  --server wss://rendezvous.exemplo.com --room teste --name Alice
HYDRARGYUM_TURN_PASSWORD='senha-forte' RUST_LOG=hydrargyum=debug,rtc_ice=debug \
  cargo run -p hydrargyum --bin hydrargyum -- \
  --server wss://rendezvous.exemplo.com \
  --turn 'turn:turn.exemplo.com:3478' --turn-user hydrargyum
RUST_LOG=hydrargyum::signaling=trace cargo run -p hydrargyum --bin rendezvous
RUST_LOG=hydrargyum=debug npm run tauri dev
```

O runtime usa `log`; não há `println!` nos caminhos de rede. Os callbacks de
dados do `cpal` continuam sem logging.

## Regras de tempo real

Nos callbacks de dados do `cpal`:

- não alocar;
- não bloquear em mutex;
- não fazer I/O;
- não usar `println!`;
- apenas ler/escrever no ring buffer.

O encoder, o NetEq, a sessão e o receiver rodam fora dos callbacks de dados. Eles
podem alocar, mas não devem bloquear a thread de áudio.

## Checklist de integração

Antes de considerar a chamada pronta:

- [ ] `cargo build --workspace` passa.
- [ ] `cargo test --workspace` passa (40 ativos + 1 ignorado).
- [ ] `cargo fmt --check` passa.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passa.
- [ ] `cargo clippy -p hydrargyum-desktop --all-targets -- -D warnings` passa.
- [ ] `npm run tauri dev` abre a janela e aceita uma URL `wss://`; `ws://` é
      rejeitado sem tentar conectar.
- [ ] `cargo test -p hydrargyum --test hardware_tests -- --ignored --nocapture` passa com
      microfone, se você for testar som local.
- [ ] Dois clientes com áudio se ouvem.
- [ ] A interface Tauri mostra os dois participantes e o link conectado quando
      um segundo cliente entra.
- [ ] Um terceiro cliente entra e todos se ouvem.
- [ ] O nono cliente é recusado com `RoomFull`.
- [ ] Matar o host faz a eleição em menos de ~4 s e o áudio dos demais continua.
- [ ] `Ctrl-C` no host transfere o host sem derrubar os links restantes.
- [ ] Logs mostram heartbeats e o novo `epoch` após failover.
- [ ] `wss://` conecta com certificado público e o proxy encaminha WebSocket.
- [ ] Com TURN configurado, os logs mostram candidatos `relay` e a chamada
      funciona entre redes com NAT restritivo.

## Limitações e próximos passos

- TURN é suportado com credenciais estáticas, mas ainda não há TURN REST API,
  credenciais temporárias ou política de relay obrigatório.
- No modo de Rendezvous externo, `wss://` exige proxy com certificado público;
  no modo padrão da UI o host termina TLS com certificado autoassinado fixado no
  convite, sem CA externa.
- O relay TURN aumenta latência e banda; ele é fallback, não um SFU.
- Não há reconexão automática após queda de rede ou do Rendezvous.
- Split-brain temporário é possível em partições; o maior `epoch` converge
  quando a rede se cura.
- A interface desktop é básica: não tem chat, histórico, seleção de dispositivo
  nem indicadores de qualidade.
- A cifragem é a do DTLS/SRTP do WebRTC; não há camada E2E adicional.
- O upload cresce aproximadamente `n-1` vezes por peer; para salas maiores seria
  necessário um SFU ou simulcast, o que está fora do MVP.

Veja [Arquitetura](arquitetura.md) para o desenho completo e
`CONTEXT_WEBRTC.md` para a especificação normativa.
