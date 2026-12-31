//! This machine: its K3s, GPUs, proxy, Rancher Desktop, the CAs it trusts, and the registry's files.

pub mod gpu;
pub mod hardware;
pub mod k3s;
pub mod proxy;
pub mod rancher_desktop;
pub mod registry;
pub mod roots;
