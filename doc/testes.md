# Testes

A suíte é dividida entre testes de lógica pura, testes de integração de rede, que rodam no CI sem placa de som, e um teste manual de hardware. O comando `cargo test --workspace` executa todos os testes de lógica/rede e marca o de hardware como `ignored`.

## Matriz atual

| Arquivo | Testes | Precisa de hardware? | O que cobre |
|---|---:|---|---|
| testes unitários em `src/` | 24 | Não | Roster, admissão, eleição, protocolo, constantes, configuração TURN e exigência de `wss://` |
| `tests/codec_tests.rs` | 3 | Não | Warmup, frames completos e resto entre chamadas do `AudioEncoder` |
| `tests/neteq_tests.rs` | 1 | Não | Decodificação real de Opus + NetEq com senoide de 1 kHz |
| `tests/receiver_tests.rs` | 1 | Não | Criação e parada do `AudioReceiver` com ring real |
| `tests/stream_tests.rs` | 4 | Não | `fill_underrun` em leitura parcial, completa, vazia e `filled` acima do tamanho |
| `tests/network_tests.rs` | 6 | Não | Malha, admissão, capacidade e failover com Rendezvous em memória |
| `tests/mesh_media_tests.rs` | 1 | Não | Pacote Opus atravessa uma `TrackLocalStaticSample` direta |
| `tests/hardware_tests.rs` | 1 (`ignored`) | Sim | Captura do microfone, contagem de amostras e resposta à voz |

Total padrão do `cargo test --workspace`: **40 testes ativos** + 1 ignorado.

Os quatro testes de `webrtc_transport::config` cobrem TURN válido, rejeição de
credenciais vazias, `turns:` e a redaction de credenciais no `Debug`. O teste de
`signaling::client` garante que `wss://` é aceito e que `ws://` só passa pelo
bypass interno usado nos testes de integração.

## Comandos

```bash
# Toda a suíte; hardware fica ignored
cargo test --workspace

# Um arquivo específico
cargo test -p hydrargyum --test codec_tests
cargo test -p hydrargyum --test neteq_tests
cargo test -p hydrargyum --test receiver_tests
cargo test -p hydrargyum --test stream_tests
cargo test -p hydrargyum --test network_tests
cargo test -p hydrargyum --test mesh_media_tests

# Teste manual de hardware (interativo)
cargo test -p hydrargyum --test hardware_tests -- --ignored --nocapture

# Ver a saída dos testes de NetEq ou de rede
cargo test -p hydrargyum --test neteq_tests -- --nocapture
cargo test -p hydrargyum --test network_tests -- --nocapture
```

## Interface Tauri

A interface desktop não tem teste automatizado; a lógica de rede continua coberta
pelos testes da biblioteca. Para verificar a ponte Tauri:

```bash
npm install
cargo check -p hydrargyum-desktop
cargo clippy -p hydrargyum-desktop --all-targets -- -D warnings
npm run tauri dev
```

A interface não inicia servidor local e não aceita `ws://`. Para testá-la, é
preciso um Rendezvous publicado em `wss://` (veja
[Implantação de referência](../deploy/README.md)):

1. Abra a interface e informe a URL `wss://`.
2. Desmarque o áudio e entre na sala.
3. Inicie um segundo cliente pela CLI com a mesma URL:
   `cargo run -p hydrargyum --bin hydrargyum -- --server wss://... --room teste --name Bob --no-audio`.
4. Confirme que o painel mostra 2 participantes, 1 link conectado e o host.
5. Clique em **Sair** e confirme que o status volta para **Desconectado** e que
   o host é transferido para Bob.

A chamada com áudio real continua sendo o teste de hardware descrito abaixo. O
handshake `wss://` foi verificado contra um servidor público com CA válida; a
chamada com TURN depende de um servidor coturn acessível e deve ser testada na
rede de destino.

## `codec_tests.rs`

### `encoder_discards_warmup_and_emits_one_packet_per_frame`

- Gera uma senoide de 440 Hz com 1 segundo de warmup + 10 frames de 960 samples.
- Escreve tudo no ring, chama `process()`.
- Espera 10 pacotes, todos não vazios e com no máximo 4000 bytes.

Prova que o warmup é descartado e que cada frame completo gera um pacote.

### `encoder_returns_nothing_before_a_full_frame`

- Escreve warmup + 959 amostras.
- `process()` deve devolver vazio.
- Escreve mais 1 amostra.
- `process()` deve devolver 1 pacote.

Prova que o encoder não emite frame incompleto e que o acumulador preserva o resto.

### `encoder_keeps_remainder_between_rounds`

- Escreve warmup + 1 frame + meio frame.
- Primeira chamada devolve 1 pacote.
- Escreve o outro meio frame.
- Segunda chamada devolve mais 1 pacote.

Prova que o resto entre chamadas é mantido.

## `neteq_tests.rs`

### `neteq_decodes_1khz_sine_with_correlation`

Este é o teste mais importante da recepção. Ele prova que o adaptador `NetEqOpusDecoder` decodifica Opus de verdade, e não um stub.

Fluxo:

1. Gera 1 segundo de warmup + 100 frames de 20 ms de uma senoide de **1 kHz**.
2. Codifica com `AudioEncoder`.
3. Guarda a referência: o sinal de entrada depois do warmup.
4. Cria um `JitterEngine`.
5. Para cada pacote, monta um `AudioPacket` com:
   - sequence number `i`;
   - timestamp `i * 960`;
   - SSRC 1;
   - payload type 111;
   - `marker = true` no primeiro;
   - payload Opus.
6. Insere no engine e chama `mix_frame` duas vezes por pacote, acumulando 2 segundos de saída.
7. Ignora o primeiro segundo da saída.
8. Pega uma janela de 0,5 s e procura o atraso (lag) entre 0 e 250 ms que maximiza a correlação normalizada com a referência.
9. Verifica:
   - RMS da saída > 0,01 (não é silêncio);
   - correlação > 0,7 (a saída corresponde ao sinal de 1 kHz).

Por que 1 kHz e não 440 Hz: o teste precisa distinguir o sinal real de um tom de teste ou de silêncio. A senoide de 1 kHz é bem diferente de um tom de 440 Hz e tem correlação baixa com ele. O teste falhou com o stub antigo (que devolvia silêncio) e passa com o decoder real.

O teste não usa hardware e roda no CI. Ele é mais lento que os outros porque codifica/decodifica 2 segundos de áudio.

## `receiver_tests.rs`

### `spawn_starts_and_stops_without_hardware`

- Cria um ring de `FRAME_SIZE * 4` (80 ms).
- Chama `AudioReceiver::spawn(playback_producer)`.
- Envia `leave(1)` pelo handle.
- Dropa o receiver, que sinaliza parada e faz `join`.

Prova que a thread pode ser criada e encerrada sem hardware. **Não** prova que o áudio é reproduzido; isso é coberto pelo teste de NetEq e pelo teste manual de hardware.

## `stream_tests.rs`

Testa `fill_underrun` sem `cpal`:

1. **Leitura parcial:** 3 amostras preenchidas, 5 viram zero.
2. **Leitura completa:** nada muda.
3. **Leitura vazia:** tudo vira zero.
4. **`filled` acima do tamanho:** é limitado ao tamanho; nada muda.

Esses testes garantem que underrun não deixa lixo antigo no buffer de saída.

## `network_tests.rs`

Sobe um `RendezvousServer` em memória e sessões com `enable_audio = false`. O
Rendezvous efêmero fala `ws://` no loopback e as sessões usam o bypass interno
`allow_insecure_transport`; a aplicação não expõe esse caminho. O transporte
WebRTC usa candidatos locais, sem STUN. Os seis testes cobrem:

1. **`dois_peers_estabelecem_malha_e_desconectam_graciosamente`** — dois peers
   chegam a uma conexão direta cada; `Ctrl-C` remove o roster corretamente.
2. **`entradas_simultaneas_convergem_sem_split_brain`** — vários `JoinRequest`
   concorrentes produzem um único host e um roster convergente.
3. **Nono participante** — oito peers formam 28 links (7 por peer) e o nono
   recebe `SessionError::JoinRejected(RejectReason::RoomFull)`.
4. **`failover_abrupto_elege_o_membro_vivo_mais_antigo`** — matar o host elege
   o membro vivo com menor `(join_timestamp, peer_id)`.
5. **`host_gracioso_transfere_para_o_mais_antigo`** — a saída graciosa usa
   `HostTransfer` e incrementa o `epoch`.
6. **`timeout_de_heartbeat_dispara_eleicao_sem_peerleft`** — bloqueia o runtime
   do host para provar que a eleição acontece só pelo timeout, sem `PeerLeft`.
   Esse teste usa `peer_timeout` de 2 s; o padrão de produção é 3,5 s.

## `mesh_media_tests.rs`

### `pacote_opus_atravessa_a_track_direta`

Cria duas `PeerConnection`s locais, adiciona uma `TrackLocalStaticSample` e
verifica que dois payloads Opus chegam do outro lado com o mesmo SSRC, sequence
numbers consecutivos, payload type 111 e timestamp avançando `FRAME_SIZE` (960)
entre pacotes. Não usa `cpal`; prova que o caminho de mídia do transporte está
ligado à track e que o packetizer mantém o relógio RTP entre escritas.

## `hardware_tests.rs`

### `mic_samples_and_voice_are_received`

Teste manual e `ignored`. Requer microfone e interação humana.

Fases:

1. **Transiente:** 5 janelas de 100 ms.
2. **Silêncio:** pede 1,5 s de silêncio; mede 15 janelas.
3. **Voz:** pede 3 s de fala contínua; mede 30 janelas.

Para cada janela calcula peak e RMS. No final:

- mediana do RMS de silêncio;
- máximo do RMS de voz;
- total de amostras recebidas.

Asserções:

- A contagem de amostras deve ficar entre 90% e 110% do esperado pela duração.
- A voz deve ter RMS > 0,005 e ser pelo menos 5× maior que o ruído de fundo.

Ele usa `println!` fora do callback; o callback de captura só escreve no ring. O teste não usa saída de áudio.

Para rodar:

```bash
cargo test -p hydrargyum --test hardware_tests -- --ignored --nocapture
```

## Como adicionar um teste

- Lógica pura: crie `tests/<nome>_tests.rs` e use apenas APIs públicas.
- Não dependa de placa de som em testes de lógica.
- Se precisar de hardware, marque `#[ignore]` e documente o comando.
- Para testar o encoder, use um ring real e escreva amostras suficientes para o warmup.
- Para testar o NetEq, monte `AudioPacket`s com timestamp e sequence number coerentes.
- Para testar underrun, use `fill_underrun` diretamente.

## Limitações da suíte

- Não há teste de integração completo captura → encoder → rede → NetEq →
  reprodução com hardware.
- Não há teste de múltiplos participantes no `JitterEngine`.
- Não há teste de fila cheia (`push_packet` retornando `false`).
- Não há teste de perda/reordenação de pacotes no NetEq.
- Não há teste com TURN nem com NAT real; os testes de rede usam candidatos
  locais.
- Não há teste de split-brain sob partição arbitrária; apenas a convergência
  normal é verificada.
- O teste de hardware depende do ambiente e não é determinístico.
