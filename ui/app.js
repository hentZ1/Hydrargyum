const tauri = window.__TAURI__;
const invoke = tauri?.core?.invoke;
const listen = tauri?.event?.listen;
const hasTauri = typeof invoke === "function" && typeof listen === "function";

const el = {
  form: document.querySelector("#join-form"),
  server: document.querySelector("#server"),
  room: document.querySelector("#room"),
  name: document.querySelector("#name"),
  audio: document.querySelector("#audio"),
  turnUrl: document.querySelector("#turn-url"),
  turnUsername: document.querySelector("#turn-username"),
  turnPassword: document.querySelector("#turn-password"),
  join: document.querySelector("#join"),
  leave: document.querySelector("#leave"),
  clearLog: document.querySelector("#clear-log"),
  badge: document.querySelector("#status-badge"),
  warning: document.querySelector("#tauri-warning"),
  statState: document.querySelector("#stat-state"),
  statPeer: document.querySelector("#stat-peer"),
  statParticipant: document.querySelector("#stat-participant"),
  statHost: document.querySelector("#stat-host"),
  statMembers: document.querySelector("#stat-members"),
  statConnected: document.querySelector("#stat-connected"),
  statAudio: document.querySelector("#stat-audio"),
  participants: document.querySelector("#participants"),
  log: document.querySelector("#log"),
};

let currentStatus = null;
let joining = false;
let leaving = false;
let statusEventDuringJoin = false;
let sessionEndedDuringJoin = false;

function errorText(error) {
  if (typeof error === "string") return error;
  if (error?.message) return error.message;
  try {
    return JSON.stringify(error);
  } catch {
    return String(error);
  }
}

function shortId(value) {
  if (!value || typeof value !== "string") return "—";
  return value.slice(0, 8);
}

function setBadge(kind, text) {
  el.badge.className = `badge ${kind}`;
  el.badge.textContent = text;
}

function setState(text, kind = "") {
  el.statState.textContent = text;
  el.statState.className = kind;
}

function log(message, kind = "info") {
  const line = document.createElement("div");
  line.className = `log-line log-${kind}`;

  const time = document.createElement("span");
  time.className = "log-time";
  time.textContent = new Date().toLocaleTimeString("pt-BR", { hour12: false });

  const text = document.createElement("span");
  text.textContent = message;

  line.append(time, text);
  el.log.append(line);

  while (el.log.children.length > 200) {
    el.log.firstElementChild?.remove();
  }
  el.log.scrollTop = el.log.scrollHeight;
}

function clearParticipants(message) {
  el.participants.replaceChildren();
  const empty = document.createElement("p");
  empty.className = "empty";
  empty.textContent = message;
  el.participants.append(empty);
}

function renderParticipants(status) {
  const members = status?.roster?.members ?? [];
  if (!status || members.length === 0) {
    clearParticipants(
      status
        ? "Aguardando o roster do host..."
        : "Entre em uma chamada para ver os participantes.",
    );
    return;
  }

  const sorted = [...members].sort((a, b) => {
    if (a.join_timestamp !== b.join_timestamp) {
      return a.join_timestamp - b.join_timestamp;
    }
    return String(a.peer_id).localeCompare(String(b.peer_id));
  });

  el.participants.replaceChildren();
  for (const member of sorted) {
    const row = document.createElement("article");
    row.className = "participant";
    row.title = member.peer_id;

    const main = document.createElement("div");
    main.className = "participant-main";

    const name = document.createElement("span");
    name.className = "participant-name";
    name.textContent =
      member.peer_id === status.peer_id
        ? "Você"
        : `Participante ${member.participant_id}`;
    main.append(name);

    if (member.peer_id === status.peer_id) {
      const tag = document.createElement("span");
      tag.className = "tag self";
      tag.textContent = "você";
      main.append(tag);
    }

    if (member.peer_id === status.host_id) {
      const tag = document.createElement("span");
      tag.className = "tag host";
      tag.textContent = "host";
      main.append(tag);
    }

    const meta = document.createElement("span");
    meta.className = "participant-meta";
    meta.textContent = `${shortId(member.peer_id)} · #${member.join_timestamp}`;

    row.append(main, meta);
    el.participants.append(row);
  }
}

function updateTurnFields() {
  const disabled = Boolean(currentStatus) || joining;
  for (const field of [el.turnUrl, el.turnUsername, el.turnPassword]) {
    field.disabled = disabled;
  }
  el.turnUrl.closest("details")?.classList.toggle("disabled", disabled);
}

function setActive(active) {
  document.body.classList.toggle("in-call", active);
  for (const field of [el.server, el.room, el.name, el.audio]) {
    field.disabled = active || joining;
  }
  updateTurnFields();
  el.join.disabled = active || joining;
  el.leave.disabled = !active || joining || leaving;
}

function renderStatus(status) {
  currentStatus = status;

  if (!status) {
    setBadge("disconnected", "Desconectado");
    setState("Desconectado");
    el.statPeer.textContent = "—";
    el.statPeer.title = "";
    el.statParticipant.textContent = "—";
    el.statHost.textContent = "—";
    el.statHost.title = "";
    el.statMembers.textContent = "0";
    el.statConnected.textContent = "0";
    el.statAudio.textContent = "—";
    renderParticipants(null);
    setActive(false);
    return;
  }

  const members = status.roster?.members?.length ?? 0;
  const connected = status.connected_peers?.length ?? 0;
  const stateText = status.admitted ? "Na chamada" : "Aguardando admissão";

  setBadge(status.admitted ? "active" : "connecting", stateText);
  setState(stateText, status.admitted ? "ok" : "warning");
  el.statPeer.textContent = shortId(status.peer_id);
  el.statPeer.title = status.peer_id;
  el.statParticipant.textContent = status.participant_id ?? "—";
  el.statHost.textContent = status.host_id ? shortId(status.host_id) : "—";
  el.statHost.title = status.host_id ?? "";
  el.statMembers.textContent = String(members);
  el.statConnected.textContent = String(connected);
  el.statAudio.textContent = status.audio_enabled ? "Ativado" : "Desativado";
  renderParticipants(status);
  setActive(true);
}

async function joinCall(event) {
  event.preventDefault();

  if (!hasTauri) {
    el.warning.classList.remove("hidden");
    log("Abra esta interface pelo aplicativo Tauri para entrar na chamada.", "error");
    return;
  }
  if (joining || currentStatus) return;

  const request = {
    server: el.server.value.trim(),
    room: el.room.value.trim() || "geral",
    name: el.name.value.trim() || "Convidado",
    audio: el.audio.checked,
    turnUrl: el.turnUrl.value.trim() || null,
    turnUsername: el.turnUsername.value.trim() || null,
    turnPassword: el.turnPassword.value || null,
  };

  if (!request.server) {
    setBadge("error", "Servidor obrigatório");
    setState("Servidor obrigatório", "error");
    log("Informe a URL do servidor Rendezvous.", "error");
    el.server.focus();
    return;
  }

  if (!/^wss:\/\//i.test(request.server)) {
    setBadge("error", "URL inválida");
    setState("URL inválida", "error");
    log("A URL do Rendezvous deve começar com wss://.", "error");
    el.server.focus();
    return;
  }

  if (request.turnUrl) {
    if (!/^turns?:/i.test(request.turnUrl)) {
      setBadge("error", "TURN inválido");
      setState("TURN inválido", "error");
      log("A URL do TURN deve começar com turn: ou turns:.", "error");
      el.turnUrl.closest("details").open = true;
      el.turnUrl.focus();
      return;
    }
    if (!request.turnUsername || !request.turnPassword) {
      setBadge("error", "TURN incompleto");
      setState("TURN incompleto", "error");
      log("Informe usuário e senha do TURN ou deixe a URL vazia.", "error");
      el.turnUrl.closest("details").open = true;
      (request.turnUsername ? el.turnPassword : el.turnUsername).focus();
      return;
    }
  } else if (request.turnUsername || request.turnPassword) {
    setBadge("error", "TURN incompleto");
    setState("TURN incompleto", "error");
    log("Informe a URL do TURN ou limpe usuário e senha.", "error");
    el.turnUrl.closest("details").open = true;
    el.turnUrl.focus();
    return;
  }

  if (request.turnUrl) {
    log("TURN configurado para relay de mídia.");
  }

  joining = true;
  statusEventDuringJoin = false;
  sessionEndedDuringJoin = false;
  setActive(false);
  setBadge("connecting", "Conectando...");
  setState("Conectando...", "warning");
  log(`Conectando a ${request.server} na sala "${request.room}"...`);

  try {
    const status = await invoke("join_call", { request });

    if (sessionEndedDuringJoin) {
      currentStatus = null;
      log("A sessão terminou logo após a conexão.", "error");
      return;
    }

    if (!statusEventDuringJoin) {
      renderStatus(status);
    }
    log(`Sessão iniciada como peer ${shortId(status.peer_id)}.`, "ok");
  } catch (error) {
    renderStatus(null);
    setBadge("error", "Falha ao entrar");
    setState("Falha ao entrar", "error");
    clearParticipants("Não foi possível entrar na chamada.");
    log(errorText(error), "error");
  } finally {
    joining = false;
    setActive(Boolean(currentStatus));
  }
}

async function leaveCall() {
  if (!hasTauri || !currentStatus || leaving || joining) return;

  leaving = true;
  setActive(true);
  setBadge("connecting", "Saindo...");
  setState("Saindo...", "warning");
  log("Saindo da chamada...");

  try {
    await invoke("leave_call");
    renderStatus(null);
    log("Você saiu da chamada.", "ok");
  } catch (error) {
    log(`Falha ao sair: ${errorText(error)}`, "error");
    try {
      const status = await invoke("get_status");
      renderStatus(status ?? null);
    } catch {
      renderStatus(null);
    }
  } finally {
    leaving = false;
    setActive(Boolean(currentStatus));
  }
}

async function setupEvents() {
  await listen("session-status", (event) => {
    if (leaving) return;
    if (joining) statusEventDuringJoin = true;
    if (event?.payload) {
      renderStatus(event.payload);
    }
  });

  await listen("session-ended", async (event) => {
    const payload = event?.payload ?? {};
    if (joining) sessionEndedDuringJoin = true;
    if (leaving) return;

    const wasActive = Boolean(currentStatus);
    renderStatus(null);

    if (payload.error) {
      setBadge("error", "Sessão encerrada");
      setState("Sessão encerrada", "error");
      log(`Sessão encerrada: ${payload.error}`, "error");
    } else if (wasActive) {
      log("Sessão encerrada.", "info");
    }

    try {
      await invoke("get_status");
    } catch {
      // A sessão já terminou; não há estado para limpar na interface.
    }
  });
}

async function init() {
  if (!hasTauri) {
    el.warning.classList.remove("hidden");
    el.join.disabled = true;
    el.leave.disabled = true;
    for (const field of [el.turnUrl, el.turnUsername, el.turnPassword]) {
      field.disabled = true;
    }
    log("Abra esta interface pelo aplicativo Tauri para usar a chamada.", "error");
    return;
  }

  try {
    await setupEvents();
  } catch (error) {
    log(`Não foi possível registrar os eventos da sessão: ${errorText(error)}`, "error");
  }

  try {
    const status = await invoke("get_status");
    if (status) {
      renderStatus(status);
      log("Sessão existente restaurada.", "info");
    } else {
      renderStatus(null);
    }
  } catch (error) {
    renderStatus(null);
    log(`Não foi possível consultar o status: ${errorText(error)}`, "error");
  }

  log("Pronto. Informe um Rendezvous wss:// para entrar na chamada.", "info");
}

el.form.addEventListener("submit", joinCall);
el.leave.addEventListener("click", leaveCall);
el.clearLog.addEventListener("click", () => el.log.replaceChildren());

init();
