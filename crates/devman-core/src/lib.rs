//! devman-core: Android SDK / AVD / adb helpers (no GUI dependency).

pub mod adb;
pub mod armcompat;
pub mod avd;
pub mod backend;
pub mod bridge;
pub mod btbridge;
pub mod cache;
pub mod container;
pub mod hostcheck;
pub mod ini;
pub mod installer;
pub mod process;
pub mod profile;
pub mod qemu;
pub mod runner;
pub mod sdk;
pub mod settings;
pub mod syspath;

pub use adb::{parse_adb_devices, AdbDevice, DeviceState};
pub use avd::{api_label, format_size, Avd, AvdHome, FormFactor};
pub use backend::{ArmSupport, Availability, Backend, VmKey};
pub use bridge::{
    AvdRepository, DeviceBridge, DeviceDefinition, DeviceProps, GuestOps, ImageCatalog,
    LaunchOptions, SdkBridge, SystemImage, VirtualDevice,
};
pub use runner::{CommandRunner, Output, SystemRunner};
pub use sdk::{Diagnostics, Env, SdkLocation, ToolStatus};
