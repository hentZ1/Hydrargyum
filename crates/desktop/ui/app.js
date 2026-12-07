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
  inviteBox: document.querySelector("#invite-box"),
  callInvite: document.querySelector("#call-invite"),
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
  // Configurações
  settingsBtn: document.querySelector("#settings-btn"),
  settingsView: document.querySelector("#settings-view"),
  advertiseUrl: document.querySelector("#advertise-url"),
  detectIp: document.querySelector("#detect-ip"),
  detectIpStatus: document.querySelector("#detect-ip-status"),
  upnpToggle: document.querySelector("#upnp-toggle"),
  upnpStatus: document.querySelector("#upnp-status"),
  upnpTest: document.querySelector("#upnp-test"),
  createTurnToggle: document.querySelector("#create-turn-toggle"),
  turnUrl: document.querySelector("#turn-url"),
  turnUsername: document.querySelector("#turn-username"),
  turnPassword: document.querySelector("#turn-password"),
  themeDark: document.querySelector("#theme-dark"),
  themeLight: document.querySelector("#theme-light"),
  settingsSave: document.querySelector("#settings-save"),
  settingsClose: document.querySelector("#settings-close"),
};

let currentStatus = null;
let calling = false;
let hangingUp = false;
let settingsOpen = false;
// Eventos recebidos enquanto uma chamada está sendo iniciada/encerrada não
// podem ser descartados: são reaplicados quando a transição termina.
let pendingSessionEvents = [];
let statusTimer = null;

function clearStatusTimer() {
  if (statusTimer !== null) {
    clearTimeout(statusTimer);
    statusTimer = null;
  }
}

function scheduleStatusRestore(delay, restore) {
  clearStatusTimer();
  statusTimer = setTimeout(() => {
    statusTimer = null;
    restore();
  }, delay);
}

function setStatus(kind, text) {
  // Qualquer mudança de status cancela mensagens temporárias pendentes.
  clearStatusTimer();
  el.status.className = "status " + kind;
  el.status.textContent = text;
}

function setView(active) {
  el.callView.classList.toggle("hidden", !active);
  for (const input of [el.name, el.invite]) input.disabled = active || calling;
  for (const button of [el.create, el.join]) button.disabled = active || calling;
  el.hangup.disabled = !active || calling || hangingUp;

  const isHost = active && currentStatus?.host_id === currentStatus?.peer_id;
  const hasInvite = isHost && Boolean(el.callInvite.value.trim());
  el.inviteBox.classList.toggle("hidden", !hasInvite);
  el.copyInvite.disabled = calling || hangingUp || !hasInvite;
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
    el.callInvite.value = "";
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
    el.callInvite.value = "";
  }

  setStatus(admitted ? "active" : "connecting", admitted ? "Na chamada" : "Conectando…");
  el.callRoom.textContent = "Chamada ativa";
  el.callRole.textContent = isHost ? "Host" : "Participante";
  el.callState.textContent = admitted ? "Na chamada" : "Aguardando admissão…";
  el.callConnected.textContent = String(connected);
  renderParticipants(status);
  setView(true);

  // O host precisa ver o convite em texto para poder compartilhar/copiar.
  if (isHost && !el.callInvite.value) loadInvite();
}

const SAFE_ERRORS = [
  "URL do Rendezvous inválida",
  "URL anunciada inválida",
  "URL anunciada não configurada",
  "URL do host inválida",
  "host do Rendezvous inválido",
  "falha na configuração TLS",
  "a porta do Rendezvous do host já está em uso",
  "tempo limite ao conectar ao Rendezvous",
  "tempo limite ao configurar o roteador UPnP",
  "credenciais TURN rejeitadas",
  "tempo limite de conexão ICE",
  "nenhum caminho direto",
  "sala cheia no Rendezvous",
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

// IPv6 precisa de colchetes para montar uma autoridade válida em wss://.
function formatHostForUrl(ip) {
  const value = String(ip || "").trim();
  if (!value) return "";
  return value.includes(":") && !value.startsWith("[") ? "[" + value + "]" : value;
}

async function startCall(kind) {
  if (!hasTauri) {
    el.warning.classList.remove("hidden");
    return;
  }
  if (calling || currentStatus) return;

  calling = true;
  pendingSessionEvents = [];
  setView(false);
  setStatus("connecting", "Conectando…");

  try {
    const command = kind === "create" ? "create_call" : "join_call";
    const request =
      kind === "create"
        ? {
            name: el.name.value.trim() || "Você",
            audio: true,
            enable_turn: el.createTurnToggle.checked,
          }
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
    replaySessionEvents();
    setView(Boolean(currentStatus));
  }
}

async function loadInvite() {
  if (!hasTauri || !currentStatus) return;
  try {
    const invite = await invoke("get_invite");
    if (invite && currentStatus) el.callInvite.value = invite;
    else el.callInvite.value = "";
  } catch {
    el.callInvite.value = "";
  }
  setView(Boolean(currentStatus));
}

async function writeClipboard(text) {
  if (!text) return false;

  if (navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {}
  }

  // Fallback para WebViews que bloqueiam a Clipboard API.
  const temp = document.createElement("textarea");
  temp.value = text;
  temp.setAttribute("readonly", "");
  temp.style.position = "fixed";
  temp.style.left = "-9999px";
  temp.style.opacity = "0";
  document.body.appendChild(temp);
  temp.select();

  let copied = false;
  try {
    copied = document.execCommand("copy");
  } catch {}
  temp.remove();
  return copied;
}

async function copyInvite() {
  if (!hasTauri || calling || hangingUp || !currentStatus) return;
  if (!el.callInvite.value.trim()) await loadInvite();

  const visibleInvite = el.callInvite.value.trim();
  if (!visibleInvite) {
    setStatus("error", "Convite indisponível");
    return;
  }

  let copied = false;
  try {
    const invite = await invoke("copy_invite");
    copied = await writeClipboard(invite || visibleInvite);
  } catch {
    copied = await writeClipboard(visibleInvite);
  }

  if (copied) {
    el.callInvite.select();
    setStatus("active", "Convite copiado");
    scheduleStatusRestore(2000, () => {
      if (currentStatus?.admitted) setStatus("active", "Na chamada");
    });
  } else {
    el.callInvite.focus();
    el.callInvite.select();
    setStatus("error", "Selecione e copie o código acima");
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
    replaySessionEvents();
    setView(Boolean(currentStatus));
  }
}

/* ---------- Configurações ---------- */

function openSettings() {
  settingsOpen = true;
  el.settingsView.classList.remove("hidden");
  el.settingsBtn.setAttribute("aria-pressed", "true");
  loadSettingsIntoUI();
}

function closeSettings() {
  settingsOpen = false;
  el.settingsView.classList.add("hidden");
  el.settingsBtn.setAttribute("aria-pressed", "false");
}

async function loadSettingsIntoUI() {
  if (!hasTauri) return;
  try {
    const settings = await invoke("settings_load");
    el.advertiseUrl.value = settings.advertise_url || "";
    el.upnpToggle.checked = settings.auto_upnp || false;
    el.turnUrl.value = settings.turn_url || "";
    el.turnUsername.value = settings.turn_username || "";
    el.turnPassword.value = settings.turn_password || "";
    // Tema
    const theme = settings.theme || "dark";
    applyTheme(theme, false);
    updateThemeButtons(theme);
  } catch {}
}

async function saveSettings() {
  if (!hasTauri) return;
  const advertiseUrl = el.advertiseUrl.value.trim();
  const theme = document.documentElement.getAttribute("data-theme") || "dark";
  const settings = {
    advertise_url: advertiseUrl || null,
    theme,
    auto_detect_ip: false,
    auto_upnp: el.upnpToggle.checked,
    turn_url: el.turnUrl.value.trim() || null,
    turn_username: el.turnUsername.value.trim() || null,
    turn_password: el.turnPassword.value.trim() || null,
  };
  try {
    await invoke("settings_save", { settings });
    closeSettings();
    setStatus("active", "Configurações salvas");
    scheduleStatusRestore(1500, () => {
      if (currentStatus?.admitted) setStatus("active", "Na chamada");
      else setStatus("disconnected", "Desconectado");
    });
  } catch (error) {
    setStatus("error", friendlyError(error, "Falha ao salvar configurações"));
  }
}

async function detectPublicIp() {
  if (!hasTauri) return;
  if (calling || hangingUp || currentStatus) {
    el.detectIpStatus.textContent = "Encerre a chamada para detectar a porta com UPnP.";
    el.detectIpStatus.style.color = "var(--danger)";
    return;
  }
  el.detectIp.disabled = true;
  el.detectIp.textContent = "Detectando…";
  el.detectIpStatus.textContent = "";
  try {
    const ip = await invoke("settings_detect_ip");
    let host = formatHostForUrl(ip);
    if (!host) throw new Error("o serviço não retornou um IP público");
    let port = 9000;

    // Com UPnP ativo, a URL precisa usar o IP externo do roteador (o IGD é
    // IPv4); misturar um IPv6 detectado localmente com a porta mapeada geraria
    // um endereço inalcançável.
    if (el.upnpToggle.checked) {
      try {
        const result = await invoke("upnp_add_mapping");
        if (result.success && result.external_port) {
          port = result.external_port;
          if (result.external_ip) host = formatHostForUrl(result.external_ip);
          else if (host.startsWith("[")) {
            await invoke("upnp_remove_mapping").catch(() => {});
            throw new Error("o roteador não informou o IP externo IPv4 do mapeamento");
          }
        }
      } catch (error) {
        const detail = typeof error === "string" ? error : error?.message || "";
        if (detail) throw new Error(detail);
      }
    }

    el.advertiseUrl.value = "wss://" + host + ":" + port;
    el.detectIpStatus.textContent = "IP detectado: " + host + " (porta " + port + ")";
    el.detectIpStatus.style.color = "var(--success)";
  } catch (error) {
    const detail = (typeof error === "string" ? error : error?.message || "").trim();
    el.detectIpStatus.textContent = detail
      ? "Falha ao detectar IP público: " + detail
      : "Falha ao detectar IP público";
    el.detectIpStatus.style.color = "var(--danger)";
  } finally {
    el.detectIp.disabled = false;
    el.detectIp.textContent = "Detectar IP público automaticamente";
  }
}

/* ---------- UPnP ---------- */

async function testUpnp() {
  if (!hasTauri) return;
  if (calling || hangingUp || currentStatus) {
    el.upnpStatus.textContent = "Encerre a chamada para testar o UPnP.";
    el.upnpStatus.style.color = "var(--danger)";
    return;
  }

  el.upnpTest.disabled = true;
  el.upnpTest.textContent = "Testando…";
  el.upnpStatus.textContent = "";
  try {
    const result = await invoke("upnp_add_mapping");
    if (!result?.success) {
      el.upnpStatus.textContent = "UPnP falhou: " + (result?.error || "erro desconhecido");
      el.upnpStatus.style.color = "var(--danger)";
      return;
    }

    const port = result.external_port || 9000;
    const host = formatHostForUrl(result.external_ip);
    // O teste é temporário: remove o mapeamento e nunca deixa no campo uma URL
    // cuja porta acabou de ser fechada.
    let removalError = "";
    try {
      const removed = await invoke("upnp_remove_mapping");
      if (removed && !removed.success && removed.error) removalError = removed.error;
    } catch (error) {
      removalError = typeof error === "string" ? error : error?.message || "erro ao remover";
    }

    const onde = host ? " em " + host : "";
    if (removalError) {
      el.upnpStatus.textContent =
        "UPnP testado na porta " + port + onde + ", mas a remoção falhou: " + removalError +
        ". Configure a URL anunciada manualmente ou ative o UPnP automático.";
      el.upnpStatus.style.color = "var(--danger)";
    } else {
      el.upnpStatus.textContent =
        "UPnP OK: porta " + port + onde + " foi mapeada e removida (teste temporário)." +
        " Para usar, configure a URL anunciada ou ative o UPnP automático.";
      el.upnpStatus.style.color = "var(--success)";
    }
  } catch (error) {
    el.upnpStatus.textContent = "Erro ao testar UPnP: " + error;
    el.upnpStatus.style.color = "var(--danger)";
  } finally {
    el.upnpTest.disabled = false;
    el.upnpTest.textContent = "Testar UPnP agora";
  }
}

/* ---------- Tema ---------- */

function applyTheme(theme, persist = true) {
  const selected = theme === "light" ? "light" : "dark";
  document.documentElement.setAttribute("data-theme", selected);
  document.querySelector("meta[name=color-scheme]").setAttribute("content", selected);

  if (persist && hasTauri) {
    // Salva o tema imediatamente para não perder ao fechar
    invoke("settings_save", {
      settings: {
        advertise_url: el.advertiseUrl.value.trim() || null,
        theme: selected,
        auto_detect_ip: false,
        auto_upnp: el.upnpToggle.checked,
      },
    }).catch(() => {});
  }
}

function updateThemeButtons(theme) {
  if (theme === "light") {
    el.themeLight.classList.add("active");
    el.themeDark.classList.remove("active");
  } else {
    el.themeDark.classList.add("active");
    el.themeLight.classList.remove("active");
  }
}

function applySessionEvent(kind, payload) {
  if (kind === "session-status") {
    if (payload) renderStatus(payload);
    return;
  }

  renderStatus(null);
  if (payload?.error) {
    setStatus("error", friendlyError(payload.error, "Chamada encerrada"));
  } else {
    setStatus("disconnected", "Desconectado");
  }
}

function enqueueSessionEvent(kind, payload) {
  if (calling || hangingUp) {
    pendingSessionEvents.push({ kind, payload });
    return;
  }
  applySessionEvent(kind, payload);
}

function replaySessionEvents() {
  if (calling || hangingUp) return;
  const queued = pendingSessionEvents;
  pendingSessionEvents = [];
  for (const event of queued) applySessionEvent(event.kind, event.payload);
}

async function setupEvents() {
  await listen("session-status", (event) => {
    enqueueSessionEvent("session-status", event?.payload);
  });

  await listen("session-ended", (event) => {
    enqueueSessionEvent("session-ended", event?.payload ?? {});
  });
}

async function init() {
  if (!hasTauri) {
    el.warning.classList.remove("hidden");
    for (const button of [el.create, el.join, el.hangup]) button.disabled = true;
    return;
  }

  try { await setupEvents(); } catch {}

  // Aplica tema salvo antes de mostrar a interface
  try {
    const settings = await invoke("settings_load");
    const theme = settings.theme || "dark";
    applyTheme(theme, false);
    updateThemeButtons(theme);
    el.upnpToggle.checked = settings.auto_upnp || false;
    if (settings.advertise_url) {
      el.advertiseUrl.value = settings.advertise_url;
    }
  } catch {}

  try {
    const status = await invoke("get_status");
    if (status) renderStatus(status);
    else renderStatus(null);
  } catch { renderStatus(null); }
}

/* ---------- Event listeners ---------- */

el.create.addEventListener("click", () => startCall("create"));
el.join.addEventListener("click", () => startCall("join"));
el.copyInvite.addEventListener("click", copyInvite);
el.hangup.addEventListener("click", hangup);

// Configurações
el.settingsBtn.addEventListener("click", () => {
  if (settingsOpen) closeSettings();
  else openSettings();
});

el.settingsClose.addEventListener("click", closeSettings);
el.settingsSave.addEventListener("click", saveSettings);
el.detectIp.addEventListener("click", detectPublicIp);
el.upnpTest.addEventListener("click", testUpnp);
el.themeDark.addEventListener("click", () => {
  applyTheme("dark");
  updateThemeButtons("dark");
});
el.themeLight.addEventListener("click", () => {
  applyTheme("light");
  updateThemeButtons("light");
});

// Fecha configurações clicando fora (opcional: apenas ESC)
document.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape" && settingsOpen) closeSettings();
});

init();
