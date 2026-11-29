//! Configuração do Rendezvous standalone.
//!
//! Valores podem vir de arquivo JSON (`--config`) e/ou variáveis de ambiente.
//! A ordem de precedência é: padrões → arquivo → ambiente → flags de CLI.

use std::env;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

/// Prefixo de rede usado para decidir quais proxies são confiáveis e para
/// agregar limites por cliente (IPv6 é contado por /64).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IpPrefix {
    addr: IpAddr,
    prefix_len: u8,
}

impl IpPrefix {
    pub fn new(addr: IpAddr, prefix_len: u8) -> Self {
        let max = if addr.is_ipv4() { 32 } else { 128 };
        Self {
            addr,
            prefix_len: prefix_len.min(max),
        }
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(network), IpAddr::V4(candidate)) => {
                let mask = if self.prefix_len == 0 {
                    0
                } else {
                    u32::MAX << (32 - self.prefix_len)
                };
                u32::from(network) & mask == u32::from(candidate) & mask
            }
            (IpAddr::V6(network), IpAddr::V6(candidate)) => {
                let mask = if self.prefix_len == 0 {
                    0
                } else {
                    u128::MAX << (128 - self.prefix_len)
                };
                u128::from(network) & mask == u128::from(candidate) & mask
            }
            _ => false,
        }
    }
}

impl FromStr for IpPrefix {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let (addr, len) = value
            .split_once('/')
            .with_context(|| "prefixo esperado no formato IP/COMprimento")?;
        let addr = IpAddr::from_str(addr)?;
        let len: u8 = len.parse()?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        if len > max {
            anyhow::bail!(
                "prefixo {len} inválido para {}",
                if addr.is_ipv4() { 4 } else { 6 }
            );
        }
        Ok(Self::new(addr, len))
    }
}

/// Configuração efetiva do servidor. Nenhum valor é lido da rede ou do convite.
#[derive(Clone, Debug)]
pub struct RendezvousConfig {
    pub bind: SocketAddr,
    pub trusted_proxies: Vec<IpPrefix>,
    pub max_rooms_per_ip: usize,
    pub max_connections_per_minute: usize,
    pub room_ttl: Duration,
    pub ping_interval: Duration,
    pub pong_misses: usize,
    pub turn_url: Option<String>,
    pub turn_secret: Option<Vec<u8>>,
}

impl Default for RendezvousConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 9000)),
            trusted_proxies: vec![
                IpPrefix::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 32),
                IpPrefix::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 128),
            ],
            max_rooms_per_ip: 30,
            max_connections_per_minute: 120,
            room_ttl: Duration::from_secs(120),
            ping_interval: Duration::from_secs(25),
            pong_misses: 2,
            turn_url: None,
            turn_secret: None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    bind: Option<String>,
    trusted_proxies: Option<Vec<String>>,
    max_rooms_per_ip: Option<usize>,
    max_connections_per_minute: Option<usize>,
    /// Segundos.
    room_ttl: Option<u64>,
    /// Segundos.
    ping_interval: Option<u64>,
    pong_misses: Option<usize>,
    turn_url: Option<String>,
    turn_secret: Option<String>,
}

impl RendezvousConfig {
    /// Lê um arquivo JSON opcional e aplica variáveis de ambiente por cima.
    pub fn load(path: Option<&std::path::Path>) -> Result<Self> {
        let mut config = Self::default();
        if let Some(path) = path {
            let text = fs::read_to_string(path)
                .with_context(|| format!("falha ao ler {}", path.display()))?;
            let file: ConfigFile = serde_json::from_str(&text)
                .with_context(|| format!("configuração inválida em {}", path.display()))?;
            config.apply_file(file)?;
        }
        config.apply_env()?;
        config.validate()?;
        Ok(config)
    }

    /// Rejeita valores que fariam `tokio::time::interval` entrar em panic ou
    /// que desativariam a expiração/limites por engano.
    fn validate(&self) -> Result<()> {
        ensure!(
            self.ping_interval >= Duration::from_secs(1),
            "HYDRARGYUM_PING_INTERVAL_SECONDS deve ser >= 1"
        );
        ensure!(
            self.pong_misses >= 1,
            "HYDRARGYUM_PONG_MISSES deve ser >= 1"
        );
        ensure!(
            self.room_ttl >= Duration::from_secs(5),
            "HYDRARGYUM_ROOM_TTL_SECONDS deve ser >= 5"
        );
        ensure!(
            self.max_rooms_per_ip > 0 && self.max_connections_per_minute > 0,
            "limites de salas/conexões devem ser > 0"
        );
        match (&self.turn_url, &self.turn_secret) {
            (Some(url), Some(_)) => ensure!(
                url.starts_with("turn:") || url.starts_with("turns:"),
                "HYDRARGYUM_TURN_URL deve usar turn: ou turns:"
            ),
            (None, None) => {}
            _ => anyhow::bail!("TURN exige URL e segredo configurados juntos"),
        }
        Ok(())
    }

    fn apply_file(&mut self, file: ConfigFile) -> Result<()> {
        if let Some(value) = file.bind {
            self.bind = SocketAddr::from_str(&value)?;
        }
        if let Some(values) = file.trusted_proxies {
            self.trusted_proxies = values
                .iter()
                .map(|value| IpPrefix::from_str(value))
                .collect::<Result<Vec<_>>>()?;
        }
        if let Some(value) = file.max_rooms_per_ip {
            self.max_rooms_per_ip = value;
        }
        if let Some(value) = file.max_connections_per_minute {
            self.max_connections_per_minute = value;
        }
        if let Some(value) = file.room_ttl {
            self.room_ttl = Duration::from_secs(value);
        }
        if let Some(value) = file.ping_interval {
            self.ping_interval = Duration::from_secs(value);
        }
        if let Some(value) = file.pong_misses {
            self.pong_misses = value;
        }
        if let Some(value) = file.turn_url {
            self.turn_url = Some(value);
        }
        if file.turn_secret.is_some() {
            self.turn_secret = file.turn_secret.map(String::into_bytes);
        }
        Ok(())
    }

    fn apply_env(&mut self) -> Result<()> {
        if let Some(value) = env::var("HYDRARGYUM_BIND").ok() {
            self.bind = SocketAddr::from_str(&value)?;
        }
        if let Some(value) = env::var("HYDRARGYUM_TRUSTED_PROXIES").ok() {
            self.trusted_proxies = value
                .split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(IpPrefix::from_str)
                .collect::<Result<Vec<_>>>()?;
        }
        if let Some(value) = env_usize("HYDRARGYUM_MAX_ROOMS_PER_IP")? {
            self.max_rooms_per_ip = value;
        }
        if let Some(value) = env_usize("HYDRARGYUM_MAX_CONNECTIONS_PER_MINUTE")? {
            self.max_connections_per_minute = value;
        }
        if let Some(value) = env_u64("HYDRARGYUM_ROOM_TTL_SECONDS")? {
            self.room_ttl = Duration::from_secs(value);
        }
        if let Some(value) = env_u64("HYDRARGYUM_PING_INTERVAL_SECONDS")? {
            self.ping_interval = Duration::from_secs(value);
        }
        if let Some(value) = env_usize("HYDRARGYUM_PONG_MISSES")? {
            self.pong_misses = value;
        }
        if let Some(value) = env::var("HYDRARGYUM_TURN_URL").ok() {
            self.turn_url = Some(value);
        }
        if let Some(value) = env::var("HYDRARGYUM_TURN_SECRET").ok() {
            self.turn_secret = Some(value.into_bytes());
        }
        Ok(())
    }
}

fn env_usize(name: &str) -> Result<Option<usize>> {
    match env::var(name) {
        Ok(value) => value
            .parse()
            .map(Some)
            .with_context(|| format!("{name} deve ser um inteiro")),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error).context(name.to_owned()),
    }
}

fn env_u64(name: &str) -> Result<Option<u64>> {
    match env::var(name) {
        Ok(value) => value
            .parse()
            .map(Some)
            .with_context(|| format!("{name} deve ser um inteiro")),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error).context(name.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_ipv4_e_ipv6() {
        let lan = IpPrefix::from_str("192.168.0.0/16").unwrap();
        assert!(lan.contains(IpAddr::from_str("192.168.4.2").unwrap()));
        assert!(!lan.contains(IpAddr::from_str("10.0.0.1").unwrap()));

        let v6 = IpPrefix::from_str("2001:db8:1:2::/64").unwrap();
        assert!(v6.contains(IpAddr::from_str("2001:db8:1:2:ffff::9").unwrap()));
        assert!(!v6.contains(IpAddr::from_str("2001:db8:1:3::1").unwrap()));
    }

    #[test]
    fn prefix_zero_aceita_todo_mundo() {
        let any = IpPrefix::from_str("0.0.0.0/0").unwrap();
        assert!(any.contains(IpAddr::from_str("8.8.8.8").unwrap()));
    }
}
