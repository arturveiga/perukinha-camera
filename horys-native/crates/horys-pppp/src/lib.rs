//! Contrato independente de plataforma para o futuro transporte PPPP/CS2.

use thiserror::Error;

pub mod relay;
pub mod wire;

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("transporte PPPP nativo ainda não disponível")]
    Unavailable,
    #[error("sessão encerrada")]
    Closed,
    #[error("falha de transporte: {0}")]
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionStatus {
    pub connected: bool,
    pub mode: ConnectionMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionMode {
    Lan,
    PeerToPeer,
    Relay,
    Unknown,
}

pub trait Transport: Send {
    fn connect(&mut self, device_id: &str) -> Result<(), TransportError>;
    fn check(&self) -> Result<SessionStatus, TransportError>;
    fn read(&mut self, channel: u8, output: &mut [u8]) -> Result<usize, TransportError>;
    fn write(&mut self, channel: u8, input: &[u8]) -> Result<usize, TransportError>;
    fn close(&mut self) -> Result<(), TransportError>;
}
