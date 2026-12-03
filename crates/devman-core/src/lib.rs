//! devman-core: Android SDK / AVD / adb helpers (no GUI dependency).

pub mod adb;
pub mod avd;
pub mod bridge;
pub mod cache;
pub mod ini;
pub mod installer;
pub mod runner;
pub mod sdk;
pub mod settings;
pub mod syspath;

pub use adb::{parse_adb_devices, AdbDevice, DeviceState};
pub use avd::{api_label, format_size, Avd, AvdHome, FormFactor};
pub use bridge::{
    AvdRepository, DeviceBridge, DeviceDefinition, DeviceProps, ImageCatalog, LaunchOptions,
    SdkBridge, SystemImage, VirtualDevice,
};
pub use runner::{CommandRunner, Output, SystemRunner};
pub use sdk::{Diagnostics, Env, SdkLocation, ToolStatus};
