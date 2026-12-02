//! devman-core: Android SDK / AVD / adb helpers (no GUI dependency).

pub mod adb;
pub mod avd;
pub mod bridge;
pub mod ini;
pub mod installer;
pub mod runner;
pub mod sdk;

pub use adb::{parse_adb_devices, AdbDevice, DeviceState};
pub use avd::{Avd, AvdHome};
pub use bridge::{AvdRepository, DeviceBridge, DeviceDefinition, ImageCatalog, LaunchOptions, SdkBridge, SystemImage, VirtualDevice};
pub use runner::{CommandRunner, Output, SystemRunner};
pub use sdk::{Diagnostics, Env, SdkLocation, ToolStatus};
