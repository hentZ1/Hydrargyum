use std::fmt::Display;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;

use igd_next::aio::tokio::search_gateway;
use igd_next::{GetGenericPortMappingEntryError, PortMappingProtocol, SearchOptions};
use serde::{Deserialize, Serialize};

/// Porta TCP que o Rendezvous do host escuta localmente.
pub const RENDEZVOUS_PORT: u16 = 9000;

/// Duração do mapeamento no roteador (1 hora).
const LEASE_SECONDS: u32 = 3600;

/// Identificador usado para encontrar e remover o mapeamento depois.
const MAPPING_DESCRIPTION: &str = "Hydrargyum Rendezvous";

const SEARCH_TIMEOUT: Duration = Duration::from_secs(3);

/// Limite individual de cada chamada SOAP ao IGD. Sem isso, um roteador que
/// não responde prende a interface (criar/encerrar chamada) indefinidamente.
const SOAP_TIMEOUT: Duration = Duration::from_secs(4);

/// Orçamento total da varredura de remoção. Mesmo com dezenas de entradas,
/// `upnp_remove_mapping` não pode demorar mais que isso.
const REMOVE_SCAN_BUDGET: Duration = Duration::from_secs(12);

const MAX_MAPPING_ENTRIES: u32 = 256;

type Gateway = igd_next::aio::Gateway<igd_next::aio::tokio::Tokio>;

/// Resultado de uma tentativa de port forwarding.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpnpResult {
    pub success: bool,
    pub external_ip: Option<String>,
    pub external_port: Option<u16>,
    pub error: Option<String>,
}

impl UpnpResult {
    fn failure(message: impl Into<String>) -> Self {
        Self {
            success: false,
            external_ip: None,
            external_port: None,
            error: Some(message.into()),
        }
    }

    fn success(ip: IpAddr, port: u16) -> Self {
        Self {
            success: true,
            external_ip: Some(host_string(ip)),
            external_port: Some(port),
            error: None,
        }
    }
}

fn host_string(ip: IpAddr) -> String {
    match ip {
        IpAddr::V6(addr) => format!("[{addr}]"),
        IpAddr::V4(addr) => addr.to_string(),
    }
}

fn soap_error(operation: impl Display, error: impl Display) -> String {
    format!("{operation}: {error}")
}

fn soap_timeout(operation: impl Display, limit: Duration) -> String {
    format!("{operation}: tempo limite após {limit:?}")
}

/// Descobre o gateway UPnP/IGD na rede local.
async fn find_gateway() -> Result<Gateway, String> {
    let options = SearchOptions {
        timeout: Some(SEARCH_TIMEOUT),
        single_search_timeout: Some(SEARCH_TIMEOUT),
        ..Default::default()
    };

    tokio::time::timeout(SEARCH_TIMEOUT, search_gateway(options))
        .await
        .map_err(|_| "tempo limite ao procurar o roteador UPnP".to_owned())?
        .map_err(|error| format!("roteador UPnP não encontrado: {error}"))
}

/// Descobre o IP local usado para alcançar o gateway.
///
/// O `add_port` do IGD exige o endereço local concreto, não `0.0.0.0`.
fn local_address_for(gateway: SocketAddr) -> Result<SocketAddr, String> {
    let IpAddr::V4(gateway_ip) = gateway.ip() else {
        return Err("gateway UPnP IPv6 não é suportado pelo IGD".to_owned());
    };

    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .map_err(|error| format!("falha ao descobrir o IP local: {error}"))?;
    socket
        .connect(SocketAddr::new(IpAddr::V4(gateway_ip), gateway.port()))
        .map_err(|error| format!("falha ao descobrir o IP local: {error}"))?;
    let local = socket
        .local_addr()
        .map_err(|error| format!("falha ao descobrir o IP local: {error}"))?;

    Ok(SocketAddr::new(local.ip(), RENDEZVOUS_PORT))
}

/// Tenta criar um mapeamento TCP UPnP/IGD para o Rendezvous.
///
/// Primeiro tenta reservar a porta 9000 no roteador. Se ela estiver ocupada,
/// pede ao roteador qualquer porta livre e devolve a porta externa obtida para
/// que o convite anuncie o endereço correto. Cada chamada SOAP tem timeout
/// próprio, incluindo a consulta do IP externo.
pub async fn upnp_add_mapping() -> UpnpResult {
    let gateway = match find_gateway().await {
        Ok(gateway) => gateway,
        Err(error) => return UpnpResult::failure(error),
    };

    let external_ip = match tokio::time::timeout(SOAP_TIMEOUT, gateway.get_external_ip()).await {
        Ok(Ok(ip)) => ip,
        Ok(Err(error)) => {
            return UpnpResult::failure(soap_error("não foi possível obter o IP externo", error));
        }
        Err(_) => {
            return UpnpResult::failure(soap_timeout(
                "não foi possível obter o IP externo",
                SOAP_TIMEOUT,
            ));
        }
    };

    let local_addr = match local_address_for(gateway.addr) {
        Ok(addr) => addr,
        Err(error) => return UpnpResult::failure(error),
    };

    let fixed_port_error = match tokio::time::timeout(
        SOAP_TIMEOUT,
        gateway.add_port(
            PortMappingProtocol::TCP,
            RENDEZVOUS_PORT,
            local_addr,
            LEASE_SECONDS,
            MAPPING_DESCRIPTION,
        ),
    )
    .await
    {
        Ok(Ok(())) => return UpnpResult::success(external_ip, RENDEZVOUS_PORT),
        Ok(Err(error)) => soap_error("porta 9000 indisponível", error),
        Err(_) => soap_timeout("porta 9000 indisponível", SOAP_TIMEOUT),
    };

    match tokio::time::timeout(
        SOAP_TIMEOUT,
        gateway.add_any_port(
            PortMappingProtocol::TCP,
            local_addr,
            LEASE_SECONDS,
            MAPPING_DESCRIPTION,
        ),
    )
    .await
    {
        Ok(Ok(external_port)) => UpnpResult::success(external_ip, external_port),
        Ok(Err(error)) => UpnpResult::failure(format!(
            "falha ao mapear a porta TCP: {} ({fixed_port_error})",
            soap_error("tentativa de qualquer porta", error)
        )),
        Err(_) => UpnpResult::failure(format!(
            "falha ao mapear a porta TCP: {} ({fixed_port_error})",
            soap_timeout("tentativa de qualquer porta", SOAP_TIMEOUT)
        )),
    }
}

/// Remove os mapeamentos TCP criados por esta aplicação.
///
/// Varre as entradas do roteador e remove todas cuja descrição seja a do
/// Hydrargyum. Isso também cobre o caso em que o roteador escolheu uma porta
/// externa diferente de 9000. Cada SOAP tem timeout individual e a varredura
/// inteira respeita `REMOVE_SCAN_BUDGET`.
///
/// `success` significa "nenhuma operação falhou": não existir mapeamento para
/// remover não é erro, mas qualquer falha de listagem/remoção é reportada em
/// `error` (com `success = false`).
pub async fn upnp_remove_mapping() -> UpnpResult {
    let gateway = match find_gateway().await {
        Ok(gateway) => gateway,
        Err(error) => return UpnpResult::failure(error),
    };

    let scan_deadline = tokio::time::Instant::now() + REMOVE_SCAN_BUDGET;
    let mut removed = None;
    let mut errors: Vec<String> = Vec::new();

    for index in 0..MAX_MAPPING_ENTRIES {
        let remaining = scan_deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            errors.push(soap_timeout(
                "tempo limite ao varrer os mapeamentos UPnP",
                REMOVE_SCAN_BUDGET,
            ));
            break;
        }
        let limit = SOAP_TIMEOUT.min(remaining);

        let entry = match tokio::time::timeout(limit, gateway.get_generic_port_mapping_entry(index))
            .await
        {
            Ok(Ok(entry)) => entry,
            // O IGD sinaliza o fim da lista com um código específico.
            Ok(Err(GetGenericPortMappingEntryError::SpecifiedArrayIndexInvalid)) => break,
            Ok(Err(error)) => {
                errors.push(soap_error("falha ao listar mapeamentos UPnP", error));
                break;
            }
            Err(_) => {
                errors.push(soap_timeout("falha ao listar mapeamentos UPnP", limit));
                break;
            }
        };

        if entry.protocol != PortMappingProtocol::TCP
            || !entry
                .port_mapping_description
                .eq_ignore_ascii_case(MAPPING_DESCRIPTION)
        {
            continue;
        }

        let remaining = scan_deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            errors.push(soap_timeout(
                "tempo limite ao remover mapeamento UPnP",
                REMOVE_SCAN_BUDGET,
            ));
            break;
        }
        let limit = SOAP_TIMEOUT.min(remaining);

        match tokio::time::timeout(
            limit,
            gateway.remove_port(PortMappingProtocol::TCP, entry.external_port),
        )
        .await
        {
            Ok(Ok(())) => removed = Some(entry.external_port),
            Ok(Err(error)) => errors.push(soap_error(
                format!("falha ao remover a porta {}", entry.external_port),
                error,
            )),
            Err(_) => errors.push(soap_timeout(
                format!("falha ao remover a porta {}", entry.external_port),
                limit,
            )),
        }
    }

    UpnpResult {
        success: errors.is_empty(),
        external_ip: None,
        external_port: removed,
        error: (!errors.is_empty()).then(|| errors.join("; ")),
    }
}
