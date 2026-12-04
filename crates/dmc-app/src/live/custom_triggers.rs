//! Custom trigger sources polled next to the primary (OCR / MAA) source: the loopback ingress
//! for mods & scripts and read-only memory samplers. Their events enter the same rule chain.

use std::path::PathBuf;

use dmc_core::Event;
use dmc_custom_signal::{IngressConfig, MemorySignalSource, MemorySourceConfig, TcpIngressSource};
use dmc_signal::SignalSource;
use tracing::warn;

#[derive(Default)]
pub struct CustomTriggers {
    ingress: Option<TcpIngressSource>,
    memory: Vec<MemorySignalSource>,
}

impl CustomTriggers {
    pub fn build(ingress: Option<&str>, memory_configs: &[PathBuf], game: &str) -> Result<Self, String> {
        let ingress = ingress.map(|addr| TcpIngressSource::new(IngressConfig::new(addr, game)));
        let memory = memory_configs
            .iter()
            .map(|p| MemorySourceConfig::load(p).and_then(MemorySignalSource::new))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { ingress, memory })
    }

    pub fn is_empty(&self) -> bool {
        self.ingress.is_none() && self.memory.is_empty()
    }

    pub fn start(&mut self) -> Result<(), String> {
        if let Some(src) = self.ingress.as_mut() {
            src.start().map_err(|e| format!("failed to start ingress: {e}"))?;
        }
        for src in &mut self.memory {
            src.start()
                .map_err(|e| format!("failed to start memory source '{}': {e}", src.id()))?;
        }
        Ok(())
    }

    /// Append newly observed events; individual source errors are logged, never fatal.
    pub fn poll(&mut self, out: &mut Vec<Event>) -> usize {
        let before = out.len();
        if let Some(src) = self.ingress.as_mut() {
            if let Err(e) = src.poll(out) {
                warn!("ingress poll error: {e}");
            }
        }
        for src in &mut self.memory {
            if let Err(e) = src.poll(out) {
                warn!("memory source '{}' poll error: {e}", src.id());
            }
        }
        out.len() - before
    }

    pub fn stop(&mut self) {
        if let Some(src) = self.ingress.as_mut() {
            let _ = src.stop();
        }
        for src in &mut self.memory {
            let _ = src.stop();
        }
    }

    pub fn ingress_addr(&self) -> Option<String> {
        self.ingress
            .as_ref()
            .and_then(TcpIngressSource::local_addr)
            .map(|a| a.to_string())
    }

    pub fn telemetry(&self) -> serde_json::Value {
        serde_json::json!({
            "ingress": self.ingress.as_ref().map(TcpIngressSource::telemetry_snapshot),
            "memory": self.memory.iter().map(MemorySignalSource::telemetry_snapshot).collect::<Vec<_>>(),
        })
    }
}
