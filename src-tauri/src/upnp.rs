use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;

use igd_next::aio::tokio::search_gateway;
use igd_next::{PortMappingProtocol, SearchOptions};
use serde::{Deserialize, Serialize};

/// Porta TCP que o Rendezvous do host escuta localmente.
pub const RENDEZVOUS_PORT: u16 = 9000;

/// Duração do mapeamento no roteador (1 hora).
const LEASE_SECONDS: u32 = 3600;

/// Identificador usado para encontrar e remover o mapeamento depois.
const MAPPING_DESCRIPTION: &str = "Hydrargyum Rendezvous";

const SEARCH_TIMEOUT: Duration = Duration::from_secs(3);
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
/// que o convite anuncie o endereço correto.
pub async fn upnp_add_mapping() -> UpnpResult {
    let gateway = match find_gateway().await {
        Ok(gateway) => gateway,
        Err(error) => return UpnpResult::failure(error),
    };

    let external_ip = match gateway.get_external_ip().await {
        Ok(ip) => ip,
        Err(error) => {
            return UpnpResult::failure(format!("não foi possível obter o IP externo: {error}"));
        }
    };

    let local_addr = match local_address_for(gateway.addr) {
        Ok(addr) => addr,
        Err(error) => return UpnpResult::failure(error),
    };

    if gateway
        .add_port(
            PortMappingProtocol::TCP,
            RENDEZVOUS_PORT,
            local_addr,
            LEASE_SECONDS,
            MAPPING_DESCRIPTION,
        )
        .await
        .is_ok()
    {
        return UpnpResult::success(external_ip, RENDEZVOUS_PORT);
    }

    match gateway
        .add_any_port(
            PortMappingProtocol::TCP,
            local_addr,
            LEASE_SECONDS,
            MAPPING_DESCRIPTION,
        )
        .await
    {
        Ok(external_port) => UpnpResult::success(external_ip, external_port),
        Err(error) => UpnpResult::failure(format!("falha ao mapear a porta TCP: {error}")),
    }
}

/// Remove os mapeamentos TCP criados por esta aplicação.
///
/// Varre as entradas do roteador e remove todas cuja descrição seja a do
/// Hydrargyum. Isso também cobre o caso em que o roteador escolheu uma porta
/// externa diferente de 9000.
pub async fn upnp_remove_mapping() -> UpnpResult {
    let gateway = match find_gateway().await {
        Ok(gateway) => gateway,
        Err(error) => return UpnpResult::failure(error),
    };

    let mut removed = None;

    for index in 0..MAX_MAPPING_ENTRIES {
        let entry = match gateway.get_generic_port_mapping_entry(index).await {
            Ok(entry) => entry,
            Err(_) => break,
        };

        if entry.protocol != PortMappingProtocol::TCP
            || !entry
                .port_mapping_description
                .eq_ignore_ascii_case(MAPPING_DESCRIPTION)
        {
            continue;
        }

        if gateway
            .remove_port(PortMappingProtocol::TCP, entry.external_port)
            .await
            .is_ok()
        {
            removed = Some(entry.external_port);
        }
    }

    UpnpResult {
        success: true,
        external_ip: None,
        external_port: removed,
        error: None,
    }
}
