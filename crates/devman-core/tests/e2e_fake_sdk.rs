//! End-to-end test of SystemRunner + SdkBridge against stub SDK scripts (unix only).
#![cfg(unix)]

use devman_core::{
    AvdRepository, DeviceBridge, Diagnostics, Env, ImageCatalog, LaunchOptions, SdkBridge,
    SystemRunner,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

fn script(path: &std::path::Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn full_flow_with_stub_tools() {
    let base = std::env::temp_dir().join(format!("devman-e2e-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let sdk = base.join("sdk");
    let avd = base.join("avd");
    script(
        &sdk.join("platform-tools/adb"),
        r#"case "$*" in
"devices -l") echo "List of devices attached"; echo "emulator-5554 device product:x model:Pixel_7"; echo "R5 device usb:1 model:SM_G973F";;
"-s emulator-5554 emu avd name") echo Pixel_7; echo OK;;
"-s emulator-5554 emu kill") echo OK;;
pair*) echo "Successfully paired";;
esac"#,
    );
    script(&sdk.join("emulator/emulator"), r#"echo "emu started $*""#);
    script(
        &sdk.join("cmdline-tools/latest/bin/avdmanager"),
        r#"case "$*" in
"list device") printf 'id: 0 or "pixel_7"\n    Name: Pixel 7\n';;
create*) mkdir -p "$ANDROID_AVD_HOME/N.avd"; echo "abi.type=x86_64" > "$ANDROID_AVD_HOME/N.avd/config.ini"; echo "path=$ANDROID_AVD_HOME/N.avd" > "$ANDROID_AVD_HOME/N.ini";;
esac"#,
    );
    script(
        &sdk.join("cmdline-tools/latest/bin/sdkmanager"),
        r#"if [ "$1" = "--list" ] || [ "$2" = "--list" ]; then printf 'Available Packages:\n  system-images;android-34;google_apis;x86_64 | 14 | Google APIs\n'; else printf 'Downloading\r50%%\r100%%\n'; fi"#,
    );
    fs::create_dir_all(&avd).unwrap();
    std::env::set_var("ANDROID_AVD_HOME", &avd);

    let env = Env::from_process();
    let diag = Diagnostics::detect_for(Some(&sdk), &env, false);
    assert!(
        diag.problems()
            .iter()
            .all(|p| !p.contains("見つかりません（SDK")),
        "{:?}",
        diag.problems()
    );
    let b = SdkBridge::new(diag, base.join("logs"), Arc::new(SystemRunner::default()));

    let imgs = b.list_images().unwrap();
    assert_eq!(imgs.len(), 1);
    let mut lines = Vec::new();
    b.install_image(&imgs[0].package, &mut |l| lines.push(l.to_string()))
        .unwrap();
    assert_eq!(lines, ["Downloading", "50%", "100%"]);

    assert_eq!(b.list_device_definitions().unwrap()[0].id, "pixel_7");
    b.create_avd("N", &imgs[0].package, "pixel_7").unwrap();
    let v = b.list_virtual().unwrap();
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].avd.name, "N");
    assert_eq!(b.list_devices().unwrap().len(), 2);

    b.launch(
        "N",
        &LaunchOptions {
            cold_boot: true,
            ..Default::default()
        },
    )
    .unwrap();
    let log = b.log_path("N");
    for _ in 0..50 {
        if fs::read_to_string(&log)
            .map(|t| t.contains("emu started"))
            .unwrap_or(false)
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(fs::read_to_string(&log)
        .unwrap()
        .contains("-avd N -no-snapshot-load"));
    b.stop("emulator-5554").unwrap();
    assert_eq!(b.pair("h:1", "1").unwrap(), "Successfully paired");
    fs::remove_dir_all(&base).unwrap();
}
