//! SOAP 1.1 / 1.2 adapter for Ochna (ADR-003, ADR-007).

pub mod call;
pub mod client;
pub mod config;
pub mod decode;
pub mod encode;
pub mod envelope;
pub mod fault;
pub mod names;
pub mod parity;
pub mod service;
pub mod types;
pub mod writer;
pub mod wsdl;
pub mod xml;

pub use call::{Access, Call, ListArgs, Reply};
pub use config::{Limits, SoapConfig};
pub use fault::Fault;
pub use names::{SoapVersion, Verb};
pub use service::SoapService;
