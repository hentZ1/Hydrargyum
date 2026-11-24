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
- Para chamadas entre máquinas: conectividade TCP até a porta do Rendezvous e UDP
  entre os peers. STUN é usado por padrão; redes simétricas exigem TURN, que
  ainda não está configurado.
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
| `tokio-tungstenite` | 0.30.0 | WebSocket do Rendezvous |
| `serde` / `serde_json` | 1.0 | Protocolo de sinalização e controle |
| `clap` | 4.6 | CLI dos dois binários |
| `env_logger` | 0.11 | Logging dos binários e da interface |
| `thiserror` / `anyhow` | 2.0 / 1.0 | Erros tipados e contexto da CLI |
| `uuid` | 1.26 | `PeerId` |
| `tauri` / `tauri-build` | 2.12 / 2.7 | App desktop e build script |
| `@tauri-apps/cli` | 2.x | CLI de desenvolvimento/build do Tauri |

## Compilar e testar

```bash
cargo build
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

`cargo build` produz:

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
cargo check --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
```

O `cargo test` padrão roda 35 testes ativos e ignora 1 teste de hardware:

- 19 testes unitários da biblioteca (roster, eleição, protocolo, constantes);
- 3 de codec;
- 1 de NetEq;
- 1 de receiver;
- 4 de stream;
- 6 de integração de rede (`tests/network_tests.rs`);
- 1 de mídia direta (`tests/mesh_media_tests.rs`);
- 1 de hardware ignorado.

Nenhum teste de rede abre microfone ou alto-falante.

## Executando uma chamada

### 1. Inicie o Rendezvous

```bash
cargo run --bin rendezvous -- --bind 127.0.0.1:9000
```

O binário escuta WebSocket em `127.0.0.1:9000` por padrão. A opção `--bind`
aceita qualquer endereço e porta, por exemplo `0.0.0.0:9000` para aceitar
conexões da rede local.

### 2. Inicie de 2 a 8 clientes

Em terminais separados:

```bash
cargo run --bin hydrargyum -- --name Alice
cargo run --bin hydrargyum -- --name Bob
```

O primeiro cliente encontra a sala vazia e se torna host. Os seguintes pedem
admissão ao host. Use `Ctrl-C` para sair; o host faz transferência graciosa para
o participante vivo mais antigo.

Para testar em uma única máquina sem STUN:

```bash
cargo run --bin hydrargyum -- --loopback --name Alice
cargo run --bin hydrargyum -- --loopback --name Bob
cargo run --bin hydrargyum -- --loopback --name Carol
```

Para testar sem placa de som (CI, servidor ou depuração):

```bash
cargo run --bin hydrargyum -- --no-audio --loopback --name Headless
```

### Opções do cliente

| Opção | Padrão | Efeito |
|---|---|---|
| `--server` | `ws://127.0.0.1:9000` | URL WebSocket do Rendezvous |
| `--room` | `geral` | Nome lógico da sala |
| `--name` | `Hydrargyum` | Nome exibido aos demais |
| `--no-audio` | desligado | Não abre microfone/alto-falante |
| `--loopback` | desligado | Remove STUN; use apenas quando todos os peers são locais |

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

1. Clique em **Iniciar servidor local** para abrir um Rendezvous em
   `0.0.0.0:9000`, ou informe a URL de um servidor já existente.
2. Preencha a sala e o nome. Para testar sem placa de som, desmarque
   **Usar microfone e alto-falante**.
3. Use **Modo loopback** apenas quando todos os participantes estiverem na mesma
   máquina. Em rede, deixe desmarcado para usar STUN.
4. Clique em **Entrar na chamada**. O painel mostra estado, peer local,
   participante, host, total de participantes, links conectados e áudio.
5. **Sair** encerra a sessão; se você for o host, a transferência para o membro
   vivo mais antigo é feita antes de fechar.

Para duas pessoas na mesma rede, uma inicia o servidor local e a outra usa
`ws://IP-DA-MÁQUINA:9000` no campo de servidor. As duas precisam estar na mesma
sala. O servidor local não tem autenticação; use-o apenas em rede confiável.

O app usa `CallSession` e `SessionStatus` da biblioteca. O frontend fica em `ui`
(HTML/CSS/JS estático) e a ponte Rust em `src-tauri/src/lib.rs`; o núcleo de
áudio não foi alterado.

### Chamada na rede local

No servidor ou em uma máquina da rede:

```bash
cargo run --bin rendezvous -- --bind 0.0.0.0:9000
```

Nos clientes:

```bash
cargo run --bin hydrargyum -- \
  --server ws://192.168.0.10:9000 \
  --room teste \
  --name Alice
```

Libere TCP 9000 no host do Rendezvous e UDP de saída/entrada nos clientes. O
WebRTC escolhe portas UDP efêmeras; não há porta UDP fixa configurada no MVP.

O Rendezvous não tem autenticação nem TLS próprio. Use-o apenas em rede
confiável ou atrás de um proxy reverso com `wss://`.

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
cargo test --test network_tests -- --nocapture

# Opus direto por uma TrackLocalStaticSample
cargo test --test mesh_media_tests -- --nocapture
```

`tests/network_tests.rs` sobe um `RendezvousServer` em memória e sessões sem
áudio. Ele cobre:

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
| `ice_servers` | `TransportConfig` | STUN Cloudflare | Descoberta de caminho; vazio em `loopback()` |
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

### O botão “Iniciar servidor local” falha

A porta 9000 pode já estar em uso. Encerre o processo antigo ou inicie o
Rendezvous pela CLI em outra porta e informe a URL no campo de servidor:

```bash
cargo run --bin rendezvous -- --bind 0.0.0.0:9001
```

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
3. Use `--loopback` apenas quando todos estão na mesma máquina. Em rede, o
   padrão é STUN; não use `--loopback`.
4. Firewall/NAT liberam UDP entre os peers? STUN descobre o endereço público,
   mas NAT simétrico ou firewall restritivo exige TURN, ainda não implementado.
5. O payload type é 111 e o timestamp avança 960 por pacote de 20 ms?
6. `push_packet` está retornando `true`?
7. O ring de reprodução está recebendo frames? O receiver só escreve se houver
   participantes e espaço.

### Áudio de um lado só

- Um dos links pode ter ICE incompleto; confira os logs de candidatos e de
  `ConnectionStateChanged`.
- NAT/firewall assimétrico pode bloquear uma direção. TURN resolveria; não há
  fallback no MVP.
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
cargo test --test hardware_tests -- --ignored --nocapture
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
RUST_LOG=hydrargyum=debug cargo run --bin hydrargyum -- --loopback --name Alice
RUST_LOG=hydrargyum::signaling=trace cargo run --bin rendezvous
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

- [ ] `cargo build` passa.
- [ ] `cargo test` passa (35 ativos + 1 ignorado).
- [ ] `cargo fmt --check` passa.
- [ ] `cargo clippy --all-targets -- -D warnings` passa.
- [ ] `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` passa.
- [ ] `npm run tauri dev` abre a janela e o botão de servidor local funciona.
- [ ] `cargo test --test hardware_tests -- --ignored --nocapture` passa com
      microfone, se você for testar som local.
- [ ] Dois clientes com áudio se ouvem.
- [ ] A interface Tauri mostra os dois participantes e o link conectado quando
      um segundo cliente entra.
- [ ] Um terceiro cliente entra e todos se ouvem.
- [ ] O nono cliente é recusado com `RoomFull`.
- [ ] Matar o host faz a eleição em menos de ~4 s e o áudio dos demais continua.
- [ ] `Ctrl-C` no host transfere o host sem derrubar os links restantes.
- [ ] Logs mostram heartbeats e o novo `epoch` após failover.

## Limitações e próximos passos

- Não há TURN, então NATs restritivos podem impedir a conexão.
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
