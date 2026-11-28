# Arquitetura e fluxo de dados

Este documento descreve a chamada de voz P2P implementada no Hydrargyum: malha
completa de 2 a 8 participantes, sinalização por um servidor Rendezvous e mídia
Opus transportada entre os peers por WebRTC, diretamente ou via relay TURN. O
servidor de sinalização nunca recebe áudio.

A especificação normativa do bloco de rede está em `CONTEXT_WEBRTC.md`. Este
texto explica como os módulos se encaixam e onde o áudio é transformado.

## Topologia

```
                         ┌─────────────────────────┐
                         │ Rendezvous (WebSocket)  │
                         │ admissão, roster, SDP,  │
                         │ ICE                     │
                         └───────────┬─────────────┘
                                     │ sinalização (sem mídia)
          ┌──────────────────────────┼──────────────────────────┐
          │                          │                          │
     ┌────┴────┐                ┌────┴────┐                ┌────┴────┐
     │ Peer A  │◀── Opus/RTP ──▶│ Peer B  │◀── Opus/RTP ──▶│ Peer C  │
     └────┬────┘                └────┬────┘                └────┬────┘
          │                          │                          │
          └──────────────────────────┴──────────────────────────┘
                        uma RTCPeerConnection por par
```

Com `n` participantes existem `n(n-1)/2` links: 1 link para 2
participantes, 28 links para 8. Cada peer envia seu Opus para todos os outros e
decodifica/mixa localmente o que recebe.

Quando o ICE não encontra um caminho direto, o link pode usar um relay TURN; o
RTP continua sendo ponto a ponto no nível WebRTC, mas passa pelo servidor TURN.

O host é apenas um coordenador efêmero. Ele não encaminha, decodifica nem mixa
mídia. Se o host cair, as conexões de áudio entre os demais continuam ativas.

## Estrutura de módulos

```
src/
├── lib.rs                         # expõe `modules`
├── main.rs                        # cliente CLI da chamada
├── bin/
│   └── rendezvous.rs              # servidor Rendezvous mínimo
└── modules/
    ├── mod.rs                     # registra todos os módulos
    ├── audio_types/
    │   └── mod.rs                 # constantes compartilhadas
    ├── audio_io/
    │   ├── mod.rs                 # AUDIO_CONFIG
    │   ├── error.rs               # AudioError
    │   ├── ring_buff.rs           # AudioProducer, AudioConsumer, ring_buffer
    │   └── stream.rs              # builders de entrada/saída + fill_underrun
    ├── audio_dsp/
    │   ├── mod.rs                 # registra codec e jitter_buffer
    │   ├── codec.rs               # AudioEncoder
    │   └── jitter_buffer.rs       # NetEq, AudioReceiver, JitterEngine
    ├── protocol/
    │   └── mod.rs                 # IDs, roster e mensagens de sinalização/controle
    ├── signaling/
    │   ├── mod.rs                 # erros e reexports
    │   ├── client.rs              # WebSocket do participante
    │   └── server.rs              # salas e relay do Rendezvous
    ├── webrtc_transport/
    │   ├── mod.rs                 # eventos e erros do transporte
    │   ├── config.rs              # constantes, ICE e MediaEngine Opus
    │   ├── control.rs             # codec do DataChannel de controle
    │   ├── peer.rs                # uma PeerConnection direta
    │   └── mesh.rs                # malha, ofertas e candidatos ICE
    └── call_session/
        ├── mod.rs                 # loop de eventos e orquestração
        ├── membership.rs          # roster, admissão e sucessão
        ├── host.rs                # liveness e eleição determinística
        └── audio_bridge.rs        # único ponto que toca `cpal`/áudio
```

A camada desktop fica fora da biblioteca:

```
src-tauri/
├── Cargo.toml                     # pacote Tauri separado
├── tauri.conf.json                # janela e empacotamento
├── capabilities/default.json      # permissões da janela
└── src/lib.rs                     # comandos, estado e eventos da UI
ui/
├── index.html                     # formulário e painéis
├── styles.css                     # tema escuro
└── app.js                         # invoke/listen da API global do Tauri
```

O app Tauri usa `CallSession` e `SessionStatus` por meio de comandos
(`join_call`, `leave_call`, `get_status`). O frontend é estático, não tem
bundler e conversa com o Rust pela API global do Tauri. A sessão roda em uma
tarefa própria; o status é enviado por `session-status` e o fim por
`session-ended`.

Os módulos `audio_types`, `audio_io` e `audio_dsp` continuam sendo caixas-pretas.
O código de rede só usa suas APIs públicas: ring buffers, `AudioEncoder`,
`AudioReceiverHandle`, `make_audio_packet` e as constantes de protocolo.

## Responsabilidades

| Módulo | Responsabilidade | Não faz |
|---|---|---|
| `audio_types` | Fonte única de taxa, frame e payload type | Não conhece `cpal`, Opus ou rede |
| `audio_io::ring_buff` | Transportar amostras entre threads com tamanho fixo | Não codifica, não decide política de áudio |
| `audio_io::stream` | Criar streams `cpal` e ligar callbacks aos ring buffers | Não codifica, não faz jitter buffering |
| `audio_dsp::codec` | Converter `f32` capturado em pacotes Opus | Não lê hardware, não envia pela rede |
| `audio_dsp::jitter_buffer` | Reordenar, absorver jitter, ocultar perda, decodificar e mixar | Não conhece `cpal` nem RTP |
| `protocol` | Identidades, roster, mensagens de admissão e controle | Não conhece áudio, sockets ou `cpal` |
| `signaling::client` | Manter o WebSocket e entregar eventos tipados | Não abre PeerConnections |
| `signaling::server` | Registrar salas e encaminhar envelopes opacos | Não decide host, não guarda histórico, não vê mídia |
| `webrtc_transport` | Uma `RTCPeerConnection` por par, tracks Opus, ICE e DataChannel | Não conhece `cpal`, ring buffers nem regras de roster |
| `call_session` | Admissão, roster, heartbeat, eleição e ligação com áudio | Não implementa codec nem jitter buffer |
| `src-tauri` | Estado da UI, comandos Tauri e eventos | Não implementa rede, áudio nem jitter buffer |
| `ui` | Formulário, status, participantes e registro | Não acessa rede ou hardware diretamente |

## Planos de comunicação

| Plano | Transporte | Conteúdo |
|---|---|---|
| Sinalização | WebSocket sobre TLS (`wss://`) com JSON para o Rendezvous | `JoinRequest`, `JoinAccepted`, `JoinRejected`, `Offer`, `Answer`, `IceCandidate`, `RosterUpdate`, `HostClaim`, `HostTransfer`, `Leave` |
| Controle | DataChannel `hydrargyum.ctrl` em cada link | `Hello`, `Heartbeat`, `RosterSnapshot`, `SyncRequest`, `HostClaim`, `HostTransfer`, `Leave` |
| Mídia | RTP/SRTP na `RTCPeerConnection` de cada par | Opus mono, 48 kHz, payload type 111, pacotes de 20 ms |
| Reservado | DataChannel `hydrargyum.chat` | Nada é enviado no MVP |

O servidor Rendezvous não interpreta o roster nem o host. Ele só mantém os
sockets de cada sala e encaminha `payload` para um peer ou para todos, exceto o
remetente. O cliente exige `wss://`. Na implantação de referência, o binário
`rendezvous` fala WebSocket sem TLS em `127.0.0.1`, atrás de um proxy que termina
o TLS. Na UI, o modo padrão é o host publicar seu próprio Rendezvous com TLS
autoassinado: a impressão digital do certificado viaja no convite e o convidado
confia apenas nela.

## Entrada na sala

1. O peer abre o WebSocket, envia `Register` com sala, `PeerId` e nome, e espera
   `Registered`.
2. Se a sala está vazia, o primeiro peer se torna host imediatamente
   (`Membership::bootstrap`): recebe `participant_id = 1`,
   `join_timestamp = 1`, `epoch = 0` e `revision = 0`.
3. Se já existe alguém, o peer difunde `JoinRequest` e espera a decisão do host.
   Só o host admite; os demais ignoram o pedido.
4. O host atribui `participant_id` e `join_timestamp` monotônicos, incrementa
   `revision` e envia:
   - `JoinAccepted` em unicast, com o `participant_id` local e o roster completo;
   - `RosterUpdate` em broadcast pela sinalização;
   - `RosterSnapshot` pelos DataChannels já abertos.
5. O peer aceito valida o roster, publica o status e sincroniza a malha. A
   resposta autoritativa é `JoinAccepted`, aceita somente se o remetente for o
   host anunciado no próprio roster; atualizações recebidas antes dela são
   ignoradas.
6. SDP/ICE que cheguem antes de `JoinAccepted` são bufferizados (até 64 sinais)
   e drenados depois da admissão. Depois de admitido, qualquer sinal WebRTC de
   peer fora do roster é descartado. Isso impede que o nono peer contorne a
   capacidade da sala.
7. A sala aceita no máximo 8 participantes. O nono recebe
   `JoinRejected { RoomFull }`.
8. Enquanto espera, o peer repete `JoinRequest` a cada 1 s e desiste após 20 s
   (`JoinTimeout`).

## Malha WebRTC

Cada par de participantes tem uma `RTCPeerConnection` própria, criada por
`MeshTransport::ensure_peer` quando o roster é sincronizado.

- **Oferta inicial:** o peer com menor `PeerId` cria o DataChannel de controle e
  inicia a oferta. O maior é o lado *polite* do Perfect Negotiation. Em caso de
  glare, o lado *polite* faz rollback da oferta local e aceita a remota; o
  *impolite* ignora a oferta concorrente.
- **Serialização:** cada `PeerLink` tem um mutex de negociação e um
  `negotiation_id`; oferta, resposta e rollback nunca se sobrepõem no mesmo par.
- **DataChannel:** `hydrargyum.ctrl` carrega heartbeat, roster e eleição. O label
  `hydrargyum.chat` existe apenas como reserva e não é aberto.
- **Áudio:** cada link tem uma `TrackLocalStaticSample` com Opus mono. O pacote
  codificado é produzido uma vez por frame e copiado para as tracks dos links
  conectados; não há reencoding por peer.
- **Codec:** a `MediaEngine` aceita somente Opus 48 kHz mono no payload type 111,
  compatível com o NetEq existente. Não há simulcast, RTX ou vídeo.
- **ICE:** os candidatos locais saem pela sinalização. Candidatos remotos são
  guardados até a descrição remota ser aplicada. STUN é configurado por padrão;
  TURN com credenciais de longo prazo pode ser adicionado pela CLI ou interface e
  entra como candidato de relay quando a conexão direta não funciona.
- **Ciclo de vida:** links são criados para membros do roster e removidos em
  saída, remoção pelo host ou timeout. A queda do host não fecha os links de
  áudio entre os demais.

## Host e failover

O host é um coordenador temporário com quatro funções: admitir, manter o roster,
remover membros mortos e conduzir a sucessão. Ele não tem privilégio de mídia.

A ordem FIFO é `(join_timestamp, peer_id)`, atribuída pelo host na admissão e
replicada no roster. O desempate por `PeerId` garante que todos cheguem ao mesmo
sucessor sem votação.

- **Heartbeat:** cada peer envia `Heartbeat` a cada 1 s pelo DataChannel. O host
  também envia; todos marcam seus pares como vivos ao receber.
- **Timeout:** o padrão é 3.500 ms, estritamente acima dos 3.000 ms exigidos. Um
  peer recém-admitido tem 10 s de carência para abrir o DataChannel.
- **Varredura:** a cada 250 ms o host remove membros expirados; um peer comum
  verifica se o host expirou.
- **Saída graciosa:** o host escolhe o membro vivo mais antigo, incrementa o
  `epoch` e difunde `HostTransfer` pela sinalização e pelo DataChannel antes de
  sair.
- **Falha abrupta:** ao expirar o host, cada peer calcula o membro vivo mais
  antigo. Se o vencedor é ele mesmo, incrementa o `epoch` e difunde `HostClaim`;
  os demais adotam o claim. Não há votos, quórum nem eleição por maioria.
- **Fencing:** mensagens de um host antigo são rejeitadas por `epoch` menor. No
  mesmo `epoch`, um host diferente é resolvido pelo menor `PeerId`, e a revisão
  ordena atualizações do mesmo host.

Limitação conhecida: em uma partição de rede arbitrária, dois lados podem eleger
hosts diferentes temporariamente (*split-brain*). Quando a rede se cura, o maior
`epoch` vence e o critério de desempate converge para um único host. O MVP não
tem consenso distribuído nem reconexão automática.

## Caminho de envio

```
[Microfone]
    │
    ▼
callback de entrada do cpal  (thread de tempo real)
    │  producer.write(data)
    ▼
AudioProducer ── ring buffer de captura ── AudioConsumer
                                                │
                                                ▼
                                     AudioEncoder::process()
                                                │
                                  frames de 960 samples (20 ms)
                                                │
                                                ▼
                                     Vec<Vec<u8>> (Opus)
                                                │
                                                ▼
                               canal tokio para o loop da sessão
                                                │
                                                ▼
                          MeshTransport::broadcast_audio(&opus)
                                                │
                     ┌──────────────────────────┼──────────────────────────┐
                     ▼                          ▼                          ▼
              TrackLocalStaticSample     TrackLocalStaticSample     TrackLocalStaticSample
                  para o peer B              para o peer C              para o peer D
                     │                          │                          │
                     ▼                          ▼                          ▼
               RTP/SRTP direto            RTP/SRTP direto            RTP/SRTP direto
```

Passo a passo:

1. `AudioBridge::start` cria dois ring buffers de 1 s (48.000 samples), os
   streams `cpal` de entrada e saída, o `AudioReceiver` e uma thread de áudio.
2. O callback de entrada copia `&[f32]` para `AudioProducer::write`. Se o ring
   encher, as amostras novas são descartadas.
3. A thread `hydrargyum-audio` chama `AudioEncoder::process()` a cada 10 ms. O
   encoder descarta o primeiro segundo de captura (warmup) e emite um pacote
   Opus a cada 960 samples.
4. Cada pacote é enviado por um canal `tokio` ao loop da sessão.
5. O loop chama `MeshTransport::broadcast_audio`. Cada `PeerLink` conectado
   escreve o mesmo payload na sua `TrackLocalStaticSample`, com duração de
   `FRAME_MS` (20 ms). O RTP/SRTP é responsabilidade da `RTCPeerConnection`.

## Caminho de recepção

```
RTP/SRTP direto do peer
    │
    ▼
TrackRemote / evento InboundRtp
    │  (sequence number, timestamp, SSRC, payload type, marker, payload)
    ▼
make_audio_packet(...)
    │
    ▼
AudioReceiverHandle::push_packet(participant_id, packet)
    │  canal limitado (64 comandos)
    ▼
thread "audio-receiver"
    │
    ├── drain_commands: insere pacotes no JitterEngine
    │
    ▼
JitterEngine
    │  um NetEq por participante
    ▼
NetEq::get_audio()  (frames de 10 ms)
    │
    ▼
NetEqOpusDecoder  (Opus -> f32)
    │
    ▼
mix_frame: soma participantes + clamp
    │
    ▼
AudioProducer (ring de reprodução)
    │
    ▼
callback de saída do cpal
    │  consumer.read + fill_underrun
    ▼
[Alto-falante]
```

Passo a passo:

1. Cada peer recebe RTP/SRTP na conexão direta do outro participante.
2. O evento `InboundRtp` entrega o pacote ao loop da sessão, que traduz o
   `PeerId` para `ParticipantId` pelo roster.
3. `make_audio_packet` monta um `neteq::AudioPacket` com `SAMPLE_RATE`, 1 canal e
   `FRAME_MS`.
4. `AudioReceiverHandle::push_packet` não bloqueia: retorna `false` se a fila de
   64 comandos estiver cheia ou o receiver tiver sido derrubado.
5. A thread `audio-receiver` drena a fila e insere cada pacote no `JitterEngine`.
6. O `JitterEngine` mantém um `NetEq` por participante e um decoder Opus no
   payload type 111. Ele reordena, absorve jitter, oculta perda e devolve frames
   de 10 ms.
7. `mix_frame` soma todos os participantes e aplica `clamp` em `[-1.0, 1.0]`.
8. O frame é escrito no ring de reprodução até o alvo de 40 ms. O callback de
   saída lê o ring e preenche underrun com zero.

Como o host não é um SFU, cada peer recebe `n-1` fluxos e faz a mixagem
localmente. O upload de cada peer cresce aproximadamente `n-1` vezes em relação
a um único fluxo Opus.

## Threads e propriedade

| Thread | Dono do quê | Tempo real? | Observações |
|---|---|---|---|
| Callback de entrada do `cpal` | `AudioProducer` de captura | Sim | Só escreve no ring; sem alocação/bloqueio |
| Thread `hydrargyum-audio` | `AudioEncoder`, `AudioConsumer`, streams `cpal` | Não | Chama `process()` a cada 10 ms e envia pacotes ao runtime |
| Runtime `tokio` | Sessão, sinalização, malha e `AudioReceiverHandle` | Não | Entrega SDP/ICE, controla a malha e chama `push_packet` |
| Thread `audio-receiver` | `JitterEngine`, `NetEq`s e `AudioProducer` de reprodução | Não | Drena comandos, decodifica, mixa e escreve no ring |
| Callback de saída do `cpal` | `AudioConsumer` de reprodução | Sim | Só lê o ring e preenche underrun |

Consequências:

- `AudioProducer` e `AudioConsumer` são metades de um ring SPSC. Não clone as
  metades: cada lado pertence a uma única thread.
- `AudioBridge` mantém os streams vivos na thread de áudio porque `cpal::Stream`
  não é `Send` em todas as plataformas.
- O loop da sessão nunca bloqueia o callback de áudio: pacotes codificados
  chegam por canal e `push_packet` é não bloqueante.
- O `AudioReceiver` precisa continuar vivo enquanto a chamada existir. O `Drop`
  dele para a thread e faz `join`.
- `JitterEngine` não é compartilhado entre threads; pertence à thread
  `audio-receiver`.

## Buffers e latência

| Buffer/constante | Valor atual | Efeito |
|---|---|---|
| Ring de captura do `AudioBridge` | 48.000 samples (1 s) | Tolera atraso da thread de áudio; se encher, descarta áudio novo |
| Warmup do encoder | 48.000 samples (1 s) | O primeiro segundo de captura é descartado |
| Frame de entrada Opus | 960 samples (20 ms) | Unidade de pacote |
| Fila de comandos do receiver | 64 comandos | Pacotes são recusados quando enche |
| Alvo de preenchimento da reprodução | 1.920 samples (40 ms) | Amortecimento contra jitter local |
| Frame de saída do NetEq | 480 samples (10 ms) | Unidade de mixagem/reprodução |
| Atraso máximo do NetEq | 250 ms | Limite de buffering do jitter buffer |
| Sleep da thread do receiver | 2 ms | Menos CPU, adiciona latência de polling |
| Ring de reprodução do `AudioBridge` | 48.000 samples (1 s) | Se pequeno, ocorre underrun; se grande, cresce a memória |
| Sinais SDP/ICE pré-admissão | 64 entradas | Evita perder ofertas que cruzam com `JoinAccepted` |

O caminho de captura e o de reprodução são independentes. Os tamanhos de ring
acima são os usados pelo binário; a biblioteca aceita outros valores.

## Erros e logging

- `AudioError` cobre ausência de dispositivo, erro de stream e erro do Opus.
- `SignalingError` cobre WebSocket, JSON, timeout e conexão encerrada.
- `TransportError` cobre falhas de `PeerConnection`, SDP, ICE e DataChannel.
- `SessionError` agrega sinalização, transporte, áudio, admissão recusada,
  timeout de entrada, roster inválido e remoção da sala.
- Os binários e o app Tauri inicializam `env_logger` com nível padrão `info`.
  Use `RUST_LOG` para ajustar, por exemplo `RUST_LOG=hydrargyum=debug`.
- Falhas de um link são registradas e removidas localmente; elas não derrubam a
  chamada inteira. O próximo `RosterSnapshot`/`SyncRequest` pode recriar o link.

## Fronteiras e decisões

- **Malha completa, não SFU.** A mídia é direta entre os peers ou relayada por
  TURN quando o NAT impede o caminho direto; o host não vê nem encaminha áudio.
  Isso mantém a chamada viva durante a sucessão de host.
- **Rendezvous sem autoridade.** O servidor não decide admissão, não guarda
  histórico e não interpreta o roster. A autoridade é o host eleito.
- **Sem votação.** A eleição usa a ordem FIFO replicada e o menor membro vivo,
  com desempate por `PeerId`. `epoch` faz o fencing de hosts antigos.
- **Perfect Negotiation.** Reduz o custo do glare e permite rollback em um par
  simétrico, sem coordenador central de SDP.
- **Transporte desacoplado.** A sessão entrega bytes Opus ao `MeshTransport` e
  recebe pacotes RTP. Um futuro `RTCDataChannel` de chat pode ser adicionado sem
  refatorar a malha; o label já está reservado.
- **Áudio intocado.** `audio_types`, `audio_io` e `audio_dsp` não foram
  modificados; o acoplamento está concentrado em `call_session::audio_bridge`.

## O que ainda não existe

- Credenciais TURN temporárias (REST API) e política de relay obrigatório; o
  TURN estático com `turn:`/`turns:` é suportado.
- Reconexão automática após queda de rede ou do Rendezvous.
- Consenso contra partições arbitrárias (split-brain temporário é possível).
- Chat de texto e sincronização de histórico.
- Cifragem ponta a ponta além do DTLS/SRTP do WebRTC.
- Seleção explícita de dispositivo de entrada/saída.
- Indicadores de qualidade por participante na interface desktop.

Para compilar, executar e diagnosticar, veja [Operação](operacao.md).
