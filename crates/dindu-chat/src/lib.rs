//! Encrypted chat, file sending and shared project memory between two paired
//! agents, built on the Dindufiles core (identity, QUIC/TLS transport, invitation
//! codes and the verified file-transfer engine).

pub mod daemon;
pub mod home;
pub mod memory;
pub mod pair;
pub mod wire;
