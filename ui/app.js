const tauri = window.__TAURI__;
const invoke = tauri?.core?.invoke;
const listen = tauri?.event?.listen;
const hasTauri = typeof invoke === "function" && typeof listen === "function";

const el = {
  name: document.querySelector("#name"),
  invite: document.querySelector("#invite"),
  create: document.querySelector("#create"),
  join: document.querySelector("#join"),
  copyInvite: document.querySelector("#copy-invite"),
  hangup: document.querySelector("#hangup"),
  status: document.querySelector("#status"),
  warning: document.querySelector("#tauri-warning"),
  callView: document.querySelector("#call-view"),
  callRoom: document.querySelector("#call-room"),
  callRole: document.querySelector("#call-role"),
  callState: document.querySelector("#call-state"),
  callConnected: document.querySelector("#call-connected"),
  participants: document.querySelector("#participants"),
  hostNotice: document.querySelector("#host-notice"),
};

let currentStatus = null;
let calling = false;
let hangingUp = false;

function setStatus(kind, text) {
  el.status.className = "status " + kind;
  el.status.textContent = text;
}

function setView(active) {
  el.callView.classList.toggle("hidden", !active);
  for (const input of [el.name, el.invite]) input.disabled = active || calling;
  for (const button of [el.create, el.join]) button.disabled = active || calling;
  el.hangup.disabled = !active || calling || hangingUp;

  const isHost = active && currentStatus?.host_id === currentStatus?.peer_id;
  el.copyInvite.classList.toggle("hidden", !isHost);
  el.copyInvite.disabled = calling || hangingUp;
}

function renderParticipants(status) {
  const members = status?.roster?.members ?? [];
  el.participants.replaceChildren();

  if (members.length === 0) {
    const p = document.createElement("p");
    p.className = "empty";
    p.textContent = status ? "Aguardando o roster do host…" : "Sem chamada ativa.";
    el.participants.append(p);
    return;
  }

  const sorted = [...members].sort((a, b) => {
    if (a.join_timestamp !== b.join_timestamp) return a.join_timestamp - b.join_timestamp;
    return String(a.peer_id).localeCompare(String(b.peer_id));
  });

  for (const m of sorted) {
    const row = document.createElement("div");
    row.className = "participant";

    const name = document.createElement("span");
    name.className = "name";
    name.textContent = m.peer_id === status.peer_id ? "Você" : "Participante #" + m.participant_id;
    row.append(name);

    const tag = document.createElement("span");
    tag.className = "tag";
    if (m.peer_id === status.peer_id) {
      tag.className = "tag self";
      tag.textContent = "você";
    } else if (m.peer_id === status.host_id) {
      tag.className = "tag host";
      tag.textContent = "host";
    }
    row.append(tag);

    el.participants.append(row);
  }
}

function renderStatus(status) {
  const prevHost = currentStatus?.host_id;
  currentStatus = status;

  if (!status) {
    setStatus("disconnected", "Desconectado");
    el.callRoom.textContent = "Chamada ativa";
    el.callRole.textContent = "Participante";
    el.callState.textContent = "—";
    el.callConnected.textContent = "0";
    el.hostNotice.classList.add("hidden");
    el.hostNotice.textContent = "";
    renderParticipants(null);
    setView(false);
    return;
  }

  const connected = status.connected_peers?.length ?? 0;
  const isHost = status.host_id === status.peer_id;
  const admitted = status.admitted;

  if (prevHost && status.host_id && prevHost !== status.host_id) {
    const msg = isHost
      ? "Você agora é o host da chamada."
      : "O host da chamada mudou.";
    el.hostNotice.textContent = msg;
    el.hostNotice.classList.remove("hidden");
  }

  setStatus(admitted ? "active" : "connecting", admitted ? "Na chamada" : "Conectando…");
  el.callRoom.textContent = "Chamada ativa";
  el.callRole.textContent = isHost ? "Host" : "Participante";
  el.callState.textContent = admitted ? "Na chamada" : "Aguardando admissão…";
  el.callConnected.textContent = String(connected);
  renderParticipants(status);
  setView(true);
}

const SAFE_ERRORS = [
  "Configure HYDRARGYUM_ADVERTISE_URL",
  "URL do Rendezvous inválida",
  "URL anunciada inválida",
  "URL do host inválida",
  "falha na configuração TLS",
  "não foi possível conectar ao Rendezvous",
  "falha na conexão com os participantes",
  "falha no servidor de sinalização do host",
  "conexão de sinalização encerrada",
  "microfone indisponível",
  "chamada não está mais ativa",
  "convite inválido",
  "sala cheia",
  "já existe uma chamada ativa",
  "nenhuma chamada ativa",
  "tempo limite para entrar na chamada",
  "estado da sala inválido",
  "você foi removido da sala",
  "convite disponível apenas com URL pública configurada",
];

function friendlyError(error, fallback) {
  const text = typeof error === "string" ? error : "";
  if (SAFE_ERRORS.some((safe) => text.includes(safe))) return text;
  return fallback;
}

async function startCall(kind) {
  if (!hasTauri) {
    el.warning.classList.remove("hidden");
    return;
  }
  if (calling || currentStatus) return;

  calling = true;
  setView(false);
  setStatus("connecting", "Conectando…");

  try {
    const command = kind === "create" ? "create_call" : "join_call";
    const request =
      kind === "create"
        ? { name: el.name.value.trim() || "Você", audio: true }
        : {
            name: el.name.value.trim() || "Você",
            audio: true,
            invite: el.invite.value.trim(),
          };
    const status = await invoke(command, { request });
    renderStatus(status);
  } catch (error) {
    renderStatus(null);
    setStatus("error", friendlyError(error, kind === "create" ? "Falha ao criar chamada" : "Falha ao entrar"));
  } finally {
    calling = false;
    setView(Boolean(currentStatus));
  }
}

async function copyInvite() {
  if (!hasTauri || calling || hangingUp || !currentStatus) return;

  try {
    const invite = await invoke("copy_invite");
    await navigator.clipboard.writeText(invite);
    setStatus("active", "Convite copiado");
    // O texto do convite nunca é exibido na interface nem salvo em log.
    setTimeout(() => {
      if (currentStatus?.admitted) setStatus("active", "Na chamada");
    }, 2000);
  } catch (error) {
    setStatus("error", friendlyError(error, "Não foi possível copiar o convite"));
  }
}

async function hangup() {
  if (!hasTauri || !currentStatus || hangingUp || calling) return;

  hangingUp = true;
  setView(true);
  setStatus("connecting", "Desligando…");

  try {
    await invoke("leave_call");
    renderStatus(null);
  } catch (error) {
    setStatus("error", friendlyError(error, "Falha ao desligar"));
  } finally {
    hangingUp = false;
    setView(Boolean(currentStatus));
  }
}

async function setupEvents() {
  await listen("session-status", (event) => {
    if (hangingUp || calling) return;
    if (event?.payload) renderStatus(event.payload);
  });

  await listen("session-ended", (event) => {
    if (calling || hangingUp) return;
    const payload = event?.payload ?? {};
    renderStatus(null);
    if (payload.error) {
      setStatus("error", friendlyError(payload.error, "Chamada encerrada"));
    } else {
      setStatus("disconnected", "Desconectado");
    }
  });
}

async function init() {
  if (!hasTauri) {
    el.warning.classList.remove("hidden");
    for (const button of [el.create, el.join, el.hangup]) button.disabled = true;
    return;
  }

  try { await setupEvents(); } catch {}

  try {
    const status = await invoke("get_status");
    if (status) renderStatus(status);
    else renderStatus(null);
  } catch { renderStatus(null); }
}

el.create.addEventListener("click", () => startCall("create"));
el.join.addEventListener("click", () => startCall("join"));
el.copyInvite.addEventListener("click", copyInvite);
el.hangup.addEventListener("click", hangup);

init();
