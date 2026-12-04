//! Custom trigger sources for `dmc live` (requirement #4: "允许自定义内存读取式、进程附加式或者
//! 单机 mod 的直接本地跨线程扳机").
//!
//! * [`ingress::TcpIngressSource`] — a loopback-only TCP listener. Any mod or script connects and
//!   writes one JSON object per line; each line becomes a [`dmc_core::Event`] and enters the same
//!   rule chain as OCR / MAA signals.
//! * [`memory::MemorySignalSource`] — read-only pointer-chain sampler built on
//!   `ReadProcessMemory`. Never injects, never writes. Emits an event whenever a configured value
//!   changes.

pub mod ingress;
pub mod memory;

pub use ingress::{parse_ingress_line, IngressConfig, IngressTelemetry, TcpIngressSource};
pub use memory::{MemoryFieldConfig, MemorySignalSource, MemorySourceConfig, MemoryTelemetry};
