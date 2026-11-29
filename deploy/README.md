# Implantação de referência: wss + TURN

Este guia descreve uma implantação mínima para chamadas entre redes diferentes:

- **Caddy** termina TLS e publica o Rendezvous em `wss://rendezvous.example.com`;
- **Rendezvous** escuta apenas em `127.0.0.1:9000`, atrás do Caddy;
- **coturn** fornece relay TURN para mídia quando o NAT impede a conexão direta;
- os clientes usam `wss://` para sinalização e `turn:` (ou `turns:`) para mídia.

O Rendezvous nunca vê os pacotes Opus. A sinalização passa pelo WebSocket; o
áudio vai direto entre os peers ou pelo TURN.

```text
Alice ──wss──► Caddy ──ws──► Rendezvous
  │
  └── áudio P2P ou TURN ◄──► Bob
```

## 1. Pré-requisitos

- VPS Linux com IP público e acesso root/sudo.
- Dois nomes DNS apontando para o IP da VPS:
  - `rendezvous.example.com` para o Rendezvous;
  - `turn.example.com` para o TURN.
- Portas liberadas:
  - TCP 80 e 443: Caddy e Let's Encrypt;
  - TCP e UDP 3478: TURN;
  - TCP 5349: TURN sobre TLS, se usar `turns:`;
  - UDP 49152–65535: faixa de relay do coturn.
- A porta 9000 **não** deve ser exposta à internet; o systemd a mantém em
  `127.0.0.1`.

Se o DNS estiver na Cloudflare, deixe o registro de `turn.example.com` como
**DNS only** (nuvem cinza). O proxy da Cloudflare não encaminha UDP para o TURN.

## 2. Compilar e instalar o Rendezvous

Na VPS, instale Rust e as dependências de build. Em Debian/Ubuntu:

```bash
sudo apt update
sudo apt install -y build-essential pkg-config libasound2-dev curl
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
```

O `libasound2-dev` é necessário porque o pacote Cargo compila a biblioteca de
áudio junto com o binário. Compile e instale:

```bash
git clone https://github.com/SEU_USUARIO/Hydrargyum.git
cd Hydrargyum
cargo build -p hydrargyum --release --bin rendezvous

sudo useradd --system --home /nonexistent --shell /usr/sbin/nologin hydrargyum
sudo install -m 0755 target/release/rendezvous /usr/local/bin/hydrargyum-rendezvous
sudo install -m 0644 deploy/hydrargyum-rendezvous.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now hydrargyum-rendezvous
sudo systemctl status hydrargyum-rendezvous --no-pager
```

Teste localmente:

```bash
curl -i http://127.0.0.1:9000
```

O WebSocket não responde a HTTP comum. `curl` pode terminar com
`Empty reply from server`; isso já mostra que a porta está aceitando conexões.
Confirme também com `ss -ltnp | grep 9000`. O importante é o Caddy conseguir
encaminhar o upgrade.

### Configuração do Rendezvous

O binário aplica a configuração nesta ordem: padrões → arquivo JSON (`--config`)
→ variáveis de ambiente → flags de CLI. Por padrão ele escuta em
`127.0.0.1:9000` e não registro IPs nem segredos em log.

```bash
# Exemplo de arquivo: /etc/hydrargyum/rendezvous.json
# {
#   "bind": "127.0.0.1:9000",
#   "max_rooms_per_ip": 30,
#   "max_connections_per_minute": 120,
#   "room_ttl": 120,
#   "ping_interval": 25,
#   "pong_misses": 2
# }
hydrargyum-rendezvous --config /etc/hydrargyum/rendezvous.json
```

Variáveis disponíveis: `HYDRARGYUM_BIND`, `HYDRARGYUM_TRUSTED_PROXIES`,
`HYDRARGYUM_MAX_ROOMS_PER_IP`, `HYDRARGYUM_MAX_CONNECTIONS_PER_MINUTE`,
`HYDRARGYUM_ROOM_TTL_SECONDS`, `HYDRARGYUM_PING_INTERVAL_SECONDS`,
`HYDRARGYUM_PONG_MISSES`, `HYDRARGYUM_TURN_URL` e `HYDRARGYUM_TURN_SECRET`.
Salas só expiram quando estão vazias; peers que param de responder aos pings
são desconectados.

## 3. Publicar o Rendezvous com TLS (Caddy)

Instale o Caddy pelo repositório oficial. Em Debian/Ubuntu:

```bash
sudo apt install -y debian-keyring debian-archive-keyring apt-transport-https curl
curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/gpg.key' \
  | sudo gpg --dearmor -o /usr/share/keyrings/caddy-stable-archive-keyring.gpg
curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/debian.deb.txt' \
  | sudo tee /etc/apt/sources.list.d/caddy-stable.list
sudo apt update
sudo apt install -y caddy
```

Copie o exemplo e ajuste o domínio:

```bash
sudo cp deploy/Caddyfile /etc/caddy/Caddyfile
sudo nano /etc/caddy/Caddyfile
```

O conteúdo deve ficar assim:

```caddyfile
rendezvous.example.com {
	reverse_proxy 127.0.0.1:9000
}
```

O Caddy 2 já substitui `X-Forwarded-For` pelo IP do cliente imediato, então não
é preciso `trusted_proxies` nesta topologia. Se houver outro proxy na frente,
configure `trusted_proxies` no Caddy e liste esse proxy em
`HYDRARGYUM_TRUSTED_PROXIES`; o Rendezvous ignora o cabeçalho de proxies que
não estão nessa lista.

Valide e recarregue:

```bash
sudo caddy validate --config /etc/caddy/Caddyfile
sudo systemctl reload caddy
sudo journalctl -u caddy -n 50 --no-pager
```

O Caddy obtém o certificado automaticamente quando o DNS já aponta para a VPS e
as portas 80/443 estão livres. Teste:

```bash
curl -I https://rendezvous.example.com
```

Uma resposta HTTP (mesmo 400/426) sem erro de certificado indica que o TLS está
funcionando. O cliente Hydrargyum usa as raízes públicas do `webpki-roots`; um
certificado autoassinado não é aceito.

## 4. Instalar e configurar o coturn

Em Debian/Ubuntu:

```bash
sudo apt update
sudo apt install -y coturn
sudo cp deploy/turnserver.conf /etc/turnserver.conf
sudo nano /etc/turnserver.conf
```

Ajuste pelo menos:

- `static-auth-secret=CHANGE_ME`: use o **mesmo segredo** configurado no
  Rendezvous (`HYDRARGYUM_TURN_SECRET`). Não adicione `user=...`: o servidor
  Rendezvous entrega credenciais temporárias pela TURN REST API, com `lt-cred-mech`
  e `use-auth-secret` (usuário `exp:hydrargyum`, senha em base64 de HMAC-SHA1);
- `realm=turn.example.com`: use o seu domínio;
- `external-ip=203.0.113.10`: use o IP público da VPS. Se ela estiver atrás de
  NAT, use `PUBLICO/PRIVADO`, por exemplo `203.0.113.10/10.0.0.10`;
- a faixa `min-port`/`max-port` deve estar liberada no firewall.

O Rendezvous precisa das variáveis do servidor para distribuir as credenciais:

```bash
HYDRARGYUM_TURN_URL='turn:turn.example.com:3478?transport=udp' \
HYDRARGYUM_TURN_SECRET='MESMO_VALOR_DE_static-auth-secret' \
  hydrargyum-rendezvous --config /etc/hydrargyum/rendezvous.json
```

Elas também podem ir no arquivo JSON (`turn_url`, `turn_secret`). O cliente
recebe as credenciais junto com a configuração ICE; não há usuário ou senha
fixos na interface.

Habilite o serviço no Debian/Ubuntu:

```bash
sudo sed -i 's/^#TURNSERVER_ENABLED=.*/TURNSERVER_ENABLED=1/' /etc/default/coturn
sudo systemctl enable --now coturn
sudo systemctl status coturn --no-pager
sudo journalctl -u coturn -n 80 --no-pager
```

Teste a alocação UDP com uma credencial REST gerada como o Rendezvous faz:

```bash
SEGREDO='MESMO_VALOR_DE_static-auth-secret'
USUARIO="$(( $(date +%s) + 3600 )):hydrargyum"
SENHA="$(printf '%s' "$USUARIO" | openssl dgst -sha1 -hmac "$SEGREDO" -binary | base64 -w0)"
turnutils_uclient -u "$USUARIO" -w "$SENHA" turn.example.com
```

Se ele alocar um relay, o TURN está funcional. Para testar `turns:`, consulte
`turnutils_uclient -h` e use o certificado configurado.

### Firewall

Com UFW:

```bash
sudo ufw allow 80/tcp
sudo ufw allow 443/tcp
sudo ufw allow 3478/tcp
sudo ufw allow 3478/udp
sudo ufw allow 5349/tcp
sudo ufw allow 49152:65535/udp
sudo ufw status
```

Se o provedor tiver firewall externo, libere as mesmas portas lá. Não abra a
porta 9000: o Rendezvous deve ficar acessível apenas pelo Caddy local.

## 5. Configurar o cliente

O app desktop **não usa variáveis de ambiente para sinalização**. Tudo é feito
em **Configurações**:

- **URL anunciada:** informe `wss://IP_PUBLICO:9000` (ou um domínio público com
  a porta encaminhada até o host). O botão **Detectar IP público** preenche o IP;
  o placeholder `wss://SEU_IP_PUBLICO:9000` é tratado como "não configurado" e
  falha com mensagem acionável antes de abrir a chamada.
- **UPnP automático:** ative para que o host tente abrir a porta no roteador e
  anuncie a porta externa escolhida por ele. O teste de UPnP é temporário: ele
  remove o mapeamento ao final e não deixa uma URL apontando para porta fechada.

O host sobe o próprio Rendezvous em `0.0.0.0:9000` com **TLS autoassinado gerado
a cada chamada**. A impressão digital do certificado vai no convite (formato v2)
e o convidado confia apenas nela. A URL anunciada precisa ser alcançável pela
máquina do convidado: encaminhe a porta 9000 até o host ou use um túnel TCP.
O Caddyfile com `reverse_proxy` deste guia é para o binário Rendezvous
standalone; ele **não** serve para o modo embutido do desktop, porque termina
TLS com outro certificado e a fixação falharia.

Na interface Tauri:

- **Host:** preencha o Nome e clique em **Criar chamada**, depois em **Copiar convite**;
- **Convidados:** cole o texto `hydrargyum://...` em **Colar convite** e clique em **Entrar com convite**.

A sala e o segredo são gerados pelo host e trafegam apenas dentro do convite.
O TURN é configurado no servidor (`HYDRARGYUM_TURN_URL` e
`HYDRARGYUM_TURN_SECRET`) e entregue aos clientes junto com a configuração de
ICE; a interface não pede URL, usuário ou senha do TURN.

Alternativas de transporte TURN:

- `turn:turn.example.com:3478?transport=tcp` — útil quando UDP é bloqueado;
- `turns:turn.example.com:5349?transport=tcp` — TURN sobre TLS, se configurado.

Pela CLI, o `--server` deve ser `wss://` e é validado antes de abrir a sessão.
As credenciais TURN temporárias vêm do Rendezvous configurado acima:

```bash
cargo run -p hydrargyum --release --bin hydrargyum -- \
  --server wss://rendezvous.example.com \
  --room reuniao-... \
  --name Alice
```

`--turn`/`--turn-user`/`--turn-password` existem apenas para um servidor TURN
estático separado (veja `--help`); não são necessários com a configuração REST
API deste guia.

## 6. Verificar a chamada

1. Inicie o app Tauri nas duas máquinas com o mesmo servidor `wss://` e a mesma
   sala.
2. Entre com áudio; confira o painel **Participantes** e **Links conectados**.
3. Para ver candidatos ICE e TURN:

   ```bash
   RUST_LOG=hydrargyum=debug,rtc_ice=debug \
     cargo run -p hydrargyum --bin hydrargyum -- \
     --server wss://rendezvous.example.com \
     --room reuniao-... --name Alice
   ```

   Procure candidatos com tipo `relay` nos logs. O TURN é fallback: se a conexão
   direta funcionar, o áudio pode nem passar pelo relay.

4. Se o link conectar mas o áudio falhar, confira as portas de relay UDP no
   firewall e o `external-ip` do coturn.

## 7. TURN sobre TLS (`turns:`)

O `wss://` já protege a sinalização. Para também proteger o TURN, obtenha um
certificado válido para `turn.example.com` e configure no coturn:

```conf
tls-listening-port=5349
cert=/etc/letsencrypt/live/turn.example.com/fullchain.pem
pkey=/etc/letsencrypt/live/turn.example.com/privkey.pem
```

Depois libere 5349/TCP, reinicie o coturn e use
`turns:turn.example.com:5349?transport=tcp` no cliente. O certificado precisa ser
de uma CA pública e o processo do coturn precisa ter permissão de leitura nos
arquivos.

## 8. Segurança e limitações

- O Rendezvous não tem autenticação. Qualquer pessoa que saiba a URL e o nome da
  sala pode tentar entrar. Use TLS e nomes de sala aleatórios. No servidor
  standalone publicado via Caddy, mantenha a porta 9000 fechada na internet;
  no modo hospedado pelo desktop, a porta anunciada precisa estar alcançável
  (encaminhamento/UPnP).
- As credenciais TURN são temporárias: o Rendezvous gera usuário `exp:hydrargyum`
  e assina com HMAC-SHA1 usando `HYDRARGYUM_TURN_SECRET` (TURN REST API). Use um
  segredo forte e mantenha `static-auth-secret` do coturn idêntico a ele.
- O TURN pode ser abusado para relay de tráfego. Monitore banda e limite o acesso
  no firewall. `no-multicast-peers` reduz alguns usos indevidos.
- O relay TURN aumenta latência e custo de banda. Para salas maiores, o próximo
  passo seria um SFU, não apenas mais TURN.
- O cliente usa `webpki-roots`. Se a sua organização usa uma CA privada, é
  necessário adaptar o build para `rustls-tls-native-roots` ou instalar a CA no
  sistema e usar essa variante.
- O Rendezvous mantém as salas em memória; reiniciá-lo derruba as sessões.
- Não há reconexão automática após queda de rede ou do servidor.
