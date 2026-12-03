//! QEMU started directly, for guests the user provides (aarch64 or x86_64
//! disk images / ISOs). SDK system images are not supported here: they only
//! boot on the emulator's own goldfish/ranchu machine.
//!
//! VMs live in `<data dir>/qemu-vms/<name>/` (never in the AVD home, which
//! Android tools would treat as broken AVDs).

pub mod qmp;

use crate::backend::{ArmSupport, Availability};
use crate::runner::CommandRunner;
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};

fn err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Arch {
    #[default]
    Aarch64,
    X86_64,
}

impl Arch {
    pub fn key(self) -> &'static str {
        match self {
            Self::Aarch64 => "aarch64",
            Self::X86_64 => "x86_64",
        }
    }
    pub fn from_key(s: &str) -> Option<Self> {
        match s {
            "aarch64" => Some(Self::Aarch64),
            "x86_64" => Some(Self::X86_64),
            _ => None,
        }
    }
}

/// Where the VM's disk is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Disk {
    /// `disk.qcow2` in the VM folder, created and deleted by devman.
    Managed,
    /// A disk image elsewhere, only referenced: never deleted by devman.
    External(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QemuVm {
    pub name: String,
    pub arch: Arch,
    pub memory_mb: u32,
    pub cpus: u32,
    pub disk: Disk,
    /// Installation media attached when started "from ISO".
    pub iso: Option<PathBuf>,
    /// Forward 127.0.0.1:<port> to the guest's adb (5555).
    pub adb_port: Option<u16>,
    /// VM folder (`qemu-vms/<name>`).
    pub dir: PathBuf,
}

const VERSION: u64 = 1;

/// `[A-Za-z0-9_-]{1,64}`: used in file names, pipe names and the window title.
pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl QemuVm {
    pub fn disk_path(&self) -> PathBuf {
        match &self.disk {
            Disk::Managed => self.dir.join("disk.qcow2"),
            Disk::External(p) => p.clone(),
        }
    }

    pub fn log_path(&self) -> PathBuf {
        self.dir.join("qemu.log")
    }

    pub fn vars_path(&self) -> PathBuf {
        self.dir.join("efivars.fd")
    }

    /// QMP endpoint: a named pipe on Windows, a Unix socket in the VM folder elsewhere.
    pub fn qmp_endpoint(&self) -> qmp::Endpoint {
        self.qmp_endpoint_for(cfg!(windows))
    }

    fn qmp_endpoint_for(&self, windows: bool) -> qmp::Endpoint {
        if windows {
            qmp::Endpoint::Pipe(format!("devman-qemu-{}", self.name))
        } else {
            qmp::Endpoint::Unix(self.dir.join("qmp.sock"))
        }
    }

    /// arm64 apps run only on an arm64 guest, and only if it is Android;
    /// devman cannot tell what the guest is, so nothing is claimed.
    pub fn arm_support(&self) -> ArmSupport {
        ArmSupport::Unknown
    }

    pub fn to_json(&self) -> String {
        let (disk_kind, disk_path) = match &self.disk {
            Disk::Managed => ("managed", Value::Null),
            Disk::External(p) => ("external", json!(p.display().to_string())),
        };
        serde_json::to_string_pretty(&json!({
            "version": VERSION,
            "name": self.name,
            "arch": self.arch.key(),
            "memory_mb": self.memory_mb,
            "cpus": self.cpus,
            "disk": disk_kind,
            "disk_path": disk_path,
            "iso": self.iso.as_ref().map(|p| p.display().to_string()),
            "adb_port": self.adb_port,
        }))
        .unwrap_or_default()
    }

    pub fn from_json(text: &str, dir: PathBuf) -> io::Result<Self> {
        let v: Value = serde_json::from_str(text).map_err(|e| err(format!("vm.json: {e}")))?;
        if v.get("version").and_then(Value::as_u64) != Some(VERSION) {
            return Err(err("vm.json: 対応していない版です"));
        }
        let s = |k: &str| v.get(k).and_then(Value::as_str);
        let name = s("name")
            .filter(|n| valid_name(n))
            .ok_or_else(|| err("vm.json: name"))?;
        let arch = s("arch")
            .and_then(Arch::from_key)
            .ok_or_else(|| err("vm.json: arch"))?;
        let disk = match s("disk") {
            Some("managed") => Disk::Managed,
            Some("external") => Disk::External(PathBuf::from(
                s("disk_path").ok_or_else(|| err("vm.json: disk_path"))?,
            )),
            _ => return Err(err("vm.json: disk")),
        };
        let num = |k: &str, d: u32, max: u32| {
            v.get(k)
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| (1..=max).contains(n))
                .unwrap_or(d)
        };
        Ok(Self {
            name: name.to_string(),
            arch,
            memory_mb: num("memory_mb", 4096, 1 << 20),
            cpus: num("cpus", 4, 64),
            disk,
            iso: s("iso").map(PathBuf::from),
            adb_port: v
                .get("adb_port")
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok())
                .filter(|p| *p >= 1024),
            dir,
        })
    }
}

/// The QEMU programs and firmware devman uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QemuInstall {
    pub dir: PathBuf,
    pub system_aarch64: Option<PathBuf>,
    pub system_x86_64: Option<PathBuf>,
    pub img: Option<PathBuf>,
    /// `edk2-aarch64-code.fd` (read-only UEFI code) and the matching variable template.
    pub aarch64_code: Option<PathBuf>,
    pub aarch64_vars: Option<PathBuf>,
}

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

impl QemuInstall {
    /// Look for QEMU in `dir` (and its `share` folder for firmware).
    pub fn in_dir(dir: &Path) -> Option<Self> {
        let pick = |names: &[&str]| names.iter().map(|n| dir.join(exe(n))).find(|p| p.is_file());
        // Windows: the `w` variants open no console window.
        let a64 = pick(&["qemu-system-aarch64w", "qemu-system-aarch64"]);
        let x64 = pick(&["qemu-system-x86_64w", "qemu-system-x86_64"]);
        if a64.is_none() && x64.is_none() {
            return None;
        }
        let fw = |name: &str| {
            [
                dir.join("share").join(name),
                dir.join(name),
                PathBuf::from("/usr/share/qemu").join(name),
                PathBuf::from("/usr/local/share/qemu").join(name),
            ]
            .into_iter()
            .find(|p| p.is_file())
        };
        Some(Self {
            dir: dir.to_path_buf(),
            system_aarch64: a64,
            system_x86_64: x64,
            img: pick(&["qemu-img"]),
            aarch64_code: fw("edk2-aarch64-code.fd"),
            aarch64_vars: fw("edk2-arm-vars.fd"),
        })
    }

    /// Search order: the folder from the settings, `%ProgramFiles%\qemu`, then
    /// absolute folders in `PATH` (never the current directory).
    pub fn find(configured: &str) -> Option<Self> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if !configured.trim().is_empty() {
            let p = PathBuf::from(configured.trim());
            dirs.push(if p.is_file() {
                p.parent().map(Path::to_path_buf).unwrap_or_default()
            } else {
                p
            });
        }
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            dirs.push(PathBuf::from(pf).join("qemu"));
        }
        dirs.extend(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .filter(|d| d.is_absolute()),
        );
        dirs.iter()
            .filter(|d| d.is_absolute())
            .find_map(|d| Self::in_dir(d))
    }

    pub fn system(&self, arch: Arch) -> Option<&Path> {
        match arch {
            Arch::Aarch64 => self.system_aarch64.as_deref(),
            Arch::X86_64 => self.system_x86_64.as_deref(),
        }
    }

    pub fn availability(this: Option<&Self>) -> Availability {
        match this {
            None => Availability::NeedsSetup(vec![
                "QEMU をインストールし、設定で qemu-system-*.exe のフォルダを指定してください（https://www.qemu.org/download/）".into(),
            ]),
            Some(q) if q.img.is_none() => {
                Availability::NeedsSetup(vec!["qemu-img が見つかりません".into()])
            }
            Some(_) => Availability::Ready,
        }
    }
}

/// Host facts that change the QEMU command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostCaps {
    pub windows: bool,
    /// Hardware acceleration for x86_64 guests (WHPX on Windows, KVM on Linux).
    pub accel: bool,
    pub cpus: u32,
}

impl HostCaps {
    pub fn detect(accel: bool) -> Self {
        Self {
            windows: cfg!(windows),
            accel,
            cpus: std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(4),
        }
    }
}

/// How the guest runs: shown next to the device (`WHPX`, `KVM`, `TCG`).
pub fn accel_label(vm: &QemuVm, host: &HostCaps) -> &'static str {
    match (vm.arch, host.accel, host.windows) {
        (Arch::X86_64, true, true) => "WHPX",
        (Arch::X86_64, true, false) => "KVM",
        _ => "TCG",
    }
}

/// Paths `build_args` needs.
#[derive(Debug, Clone)]
pub struct ArgPaths<'a> {
    pub aarch64_code: Option<&'a Path>,
}

/// QEMU command line for `vm`. Pure; only typed settings become arguments
/// (no free-form extra arguments).
pub fn build_args(
    vm: &QemuVm,
    host: &HostCaps,
    paths: &ArgPaths,
    from_iso: bool,
) -> io::Result<Vec<String>> {
    if !valid_name(&vm.name) {
        return Err(err("VM 名が不正です"));
    }
    let mut a: Vec<String> = Vec::new();
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));
    let cpus = vm.cpus.clamp(1, 64).to_string();
    let mem = vm.memory_mb.to_string();
    push(&["-name", &format!("devman-{}", vm.name)]);
    match vm.arch {
        Arch::Aarch64 => {
            let code = paths.aarch64_code.ok_or_else(|| {
                err("UEFI ファームウェア（edk2-aarch64-code.fd）が見つかりません")
            })?;
            let smp = vm.cpus.clamp(1, 4).to_string();
            push(&["-M", "virt,gic-version=3", "-accel", "tcg,thread=multi"]);
            push(&["-cpu", "max,pauth-impdef=on", "-smp", &smp, "-m", &mem]);
            push(&[
                "-drive",
                &format!("if=pflash,format=raw,readonly=on,file={}", code.display()),
                "-drive",
                &format!("if=pflash,format=raw,file={}", vm.vars_path().display()),
            ]);
            push(&["-device", "virtio-gpu-pci"]);
        }
        Arch::X86_64 => {
            push(&["-M", "q35"]);
            if host.accel {
                if host.windows {
                    // Falls back to TCG when WHPX cannot start.
                    push(&["-accel", "whpx,kernel-irqchip=off"]);
                } else {
                    push(&["-accel", "kvm"]);
                }
            }
            push(&["-accel", "tcg", "-smp", &cpus, "-m", &mem]);
            push(&["-device", "virtio-vga"]);
        }
    }
    push(&[
        "-device",
        "qemu-xhci",
        "-device",
        "usb-kbd",
        "-device",
        "usb-tablet",
    ]);
    let fwd = vm
        .adb_port
        .map(|p| format!(",hostfwd=tcp:127.0.0.1:{p}-:5555"))
        .unwrap_or_default();
    push(&[
        "-netdev",
        &format!("user,id=n0{fwd}"),
        "-device",
        "virtio-net-pci,netdev=n0",
    ]);
    let disk = vm.disk_path();
    let fmt = if disk
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("qcow2"))
    {
        "qcow2"
    } else {
        "raw"
    };
    push(&[
        "-drive",
        &format!("if=none,id=hd0,format={fmt},file={}", disk.display()),
        "-device",
        "virtio-blk-pci,drive=hd0,bootindex=1",
    ]);
    if from_iso {
        let iso = vm
            .iso
            .as_ref()
            .ok_or_else(|| err("ISO が設定されていません"))?;
        push(&[
            "-drive",
            &format!(
                "if=none,id=cd0,media=cdrom,readonly=on,file={}",
                iso.display()
            ),
            "-device",
            "virtio-scsi-pci,id=scsi0",
            "-device",
            "scsi-cd,drive=cd0,bootindex=0",
        ]);
    }
    match vm.qmp_endpoint_for(host.windows) {
        qmp::Endpoint::Pipe(name) => push(&[
            "-chardev",
            &format!("pipe,id=qmp,path={name}"),
            "-mon",
            "chardev=qmp,mode=control",
        ]),
        qmp::Endpoint::Unix(p) => {
            push(&["-qmp", &format!("unix:{},server=on,wait=off", p.display())])
        }
    }
    Ok(a)
}

/// The QEMU VMs under `<data dir>/qemu-vms`.
#[derive(Debug, Clone)]
pub struct QemuRepo {
    pub root: PathBuf,
}

impl QemuRepo {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("qemu-vms"),
        }
    }

    fn vm_dir(&self, name: &str) -> io::Result<PathBuf> {
        if !valid_name(name) {
            return Err(err("VM 名は英数字・_ - で 64 文字以内にしてください"));
        }
        Ok(self.root.join(name))
    }

    pub fn list(&self) -> Vec<QemuVm> {
        let mut v: Vec<QemuVm> = std::fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let dir = e.path();
                let text = std::fs::read_to_string(dir.join("vm.json")).ok()?;
                let vm = QemuVm::from_json(&text, dir.clone()).ok()?;
                // The folder name must match the recorded name.
                (dir.file_name()?.to_str()? == vm.name).then_some(vm)
            })
            .collect();
        v.sort_by_key(|vm| vm.name.to_lowercase());
        v
    }

    pub fn load(&self, name: &str) -> io::Result<QemuVm> {
        let dir = self.vm_dir(name)?;
        let vm = QemuVm::from_json(&std::fs::read_to_string(dir.join("vm.json"))?, dir)?;
        if vm.name != name {
            return Err(err("vm.json の名前がフォルダと一致しません"));
        }
        Ok(vm)
    }

    pub fn save(&self, vm: &QemuVm) -> io::Result<()> {
        let dir = self.vm_dir(&vm.name)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        io::Write::write_all(&mut tmp, vm.to_json().as_bytes())?;
        tmp.persist(dir.join("vm.json")).map_err(|e| e.error)?;
        Ok(())
    }

    /// Create a VM: folder, settings, a new qcow2 disk (`disk_gb`) or a
    /// reference to an existing disk, and a private UEFI variable store.
    pub fn create(
        &self,
        runner: &dyn CommandRunner,
        install: &QemuInstall,
        mut vm: QemuVm,
        disk_gb: u32,
    ) -> io::Result<QemuVm> {
        let dir = self.vm_dir(&vm.name)?;
        std::fs::create_dir_all(&self.root)?;
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(err(format!("{} はすでにあります", vm.name)))
            }
            Err(e) => return Err(e),
        }
        vm.dir = dir.clone();
        let build = || -> io::Result<()> {
            match &vm.disk {
                Disk::Managed => {
                    let img = install
                        .img
                        .as_deref()
                        .ok_or_else(|| err("qemu-img が見つかりません"))?;
                    if !(1..=4096).contains(&disk_gb) {
                        return Err(err("ディスクサイズは 1〜4096 GB で指定してください"));
                    }
                    let out = runner.run(
                        img,
                        &[
                            "create".into(),
                            "-f".into(),
                            "qcow2".into(),
                            vm.disk_path().display().to_string(),
                            format!("{disk_gb}G"),
                        ],
                    )?;
                    if !out.success() {
                        return Err(err(format!("qemu-img 失敗: {}", out.stderr.trim())));
                    }
                }
                Disk::External(p) => {
                    if !p.is_absolute() || !p.is_file() {
                        return Err(err(
                            "ディスクイメージのファイルを絶対パスで指定してください",
                        ));
                    }
                }
            }
            if vm.arch == Arch::Aarch64 {
                // Each VM gets its own copy of the variable store.
                match &install.aarch64_vars {
                    Some(t) => {
                        std::fs::copy(t, vm.vars_path())?;
                    }
                    None => {
                        let f = std::fs::File::create(vm.vars_path())?;
                        f.set_len(64 << 20)?;
                    }
                }
            }
            self.save(&vm)
        };
        if let Err(e) = build() {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }
        Ok(vm)
    }

    /// Remove a VM folder. Only a folder directly under `qemu-vms` (after
    /// resolving links) is removed; an external disk is left alone.
    pub fn delete(&self, name: &str) -> io::Result<()> {
        let vm = self.load(name)?;
        let root = self.root.canonicalize()?;
        let dir = vm.dir.canonicalize()?;
        if dir.parent() != Some(root.as_path())
            || dir.file_name().and_then(|n| n.to_str()) != Some(name)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "VM のフォルダが管理場所の外を指しています",
            ));
        }
        std::fs::remove_dir_all(dir)
    }

    /// Start a VM. Fails if it is already running.
    pub fn start(
        &self,
        runner: &dyn CommandRunner,
        install: &QemuInstall,
        host: &HostCaps,
        name: &str,
        from_iso: bool,
    ) -> io::Result<()> {
        let vm = self.load(name)?;
        if qmp::is_running(&vm.qmp_endpoint()) {
            return Err(err(format!("{name} はすでに起動しています")));
        }
        let prog = install
            .system(vm.arch)
            .ok_or_else(|| err(format!("qemu-system-{} が見つかりません", vm.arch.key())))?;
        let args = build_args(
            &vm,
            host,
            &ArgPaths {
                aarch64_code: install.aarch64_code.as_deref(),
            },
            from_iso,
        )?;
        runner.spawn_detached(prog, &args, Some(&vm.log_path()))
    }

    /// Ask the guest to shut down (ACPI), or end QEMU at once with `force`.
    pub fn stop(&self, name: &str, force: bool) -> io::Result<()> {
        let vm = self.load(name)?;
        let cmd = if force { "quit" } else { "system_powerdown" };
        qmp::execute(&vm.qmp_endpoint(), cmd).map(|_| ())
    }

    pub fn is_running(&self, vm: &QemuVm) -> bool {
        qmp::is_running(&vm.qmp_endpoint())
    }

    /// Change memory, CPUs, ISO and adb forwarding of a stopped VM.
    pub fn update(&self, vm: &QemuVm) -> io::Result<()> {
        let cur = self.load(&vm.name)?;
        if self.is_running(&cur) {
            return Err(err("停止してから変更してください"));
        }
        let new = QemuVm {
            memory_mb: vm.memory_mb,
            cpus: vm.cpus,
            iso: vm.iso.clone(),
            adb_port: vm.adb_port,
            ..cur
        };
        self.save(&new)
    }

    /// Copy a stopped VM with a managed disk (disk and UEFI variables).
    /// A VM on an external disk is not copied: two VMs on one disk corrupt it.
    pub fn duplicate(&self, src: &str, dst: &str) -> io::Result<QemuVm> {
        let vm = self.load(src)?;
        if self.is_running(&vm) {
            return Err(err("停止してから複製してください"));
        }
        if matches!(vm.disk, Disk::External(_)) {
            return Err(err(
                "既存のディスクを参照している VM は複製できません（同じディスクを 2 台で使うと壊れるため）",
            ));
        }
        let dir = self.vm_dir(dst)?;
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(err(format!("{dst} はすでにあります")))
            }
            Err(e) => return Err(e),
        }
        let new = QemuVm {
            name: dst.to_string(),
            dir: dir.clone(),
            // The copy would fight over the same port.
            adb_port: None,
            ..vm.clone()
        };
        let r = (|| -> io::Result<()> {
            for (from, to) in [
                (vm.disk_path(), new.disk_path()),
                (vm.vars_path(), new.vars_path()),
            ] {
                if from.is_file() {
                    std::fs::copy(&from, &to)?;
                }
            }
            self.save(&new)
        })();
        if let Err(e) = r {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }
        Ok(new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Output;
    use std::sync::Mutex;

    fn vm(arch: Arch) -> QemuVm {
        QemuVm {
            name: "deb".into(),
            arch,
            memory_mb: 4096,
            cpus: 8,
            disk: Disk::Managed,
            iso: Some(PathBuf::from("/isos/debian.iso")),
            adb_port: Some(5601),
            dir: PathBuf::from("/data/qemu-vms/deb"),
        }
    }

    fn host(windows: bool, accel: bool) -> HostCaps {
        HostCaps {
            windows,
            accel,
            cpus: 8,
        }
    }

    #[test]
    fn aarch64_args() {
        let code = PathBuf::from("/q/share/edk2-aarch64-code.fd");
        let a = build_args(
            &vm(Arch::Aarch64),
            &host(true, true),
            &ArgPaths {
                aarch64_code: Some(&code),
            },
            false,
        )
        .unwrap()
        .join(" ");
        assert!(a.contains("-M virt,gic-version=3 -accel tcg,thread=multi"));
        assert!(a.contains("-cpu max,pauth-impdef=on -smp 4 -m 4096"), "{a}");
        assert!(a.contains("readonly=on,file=/q/share/edk2-aarch64-code.fd"));
        // Variables are the VM's own copy.
        assert!(a.contains("if=pflash,format=raw,file=/data/qemu-vms/deb/efivars.fd"));
        assert!(a.contains("hostfwd=tcp:127.0.0.1:5601-:5555"));
        assert!(!a.contains("whpx"));
        assert!(!a.contains("cdrom"));
        assert_eq!(accel_label(&vm(Arch::Aarch64), &host(true, true)), "TCG");
        // Without firmware it cannot start.
        assert!(build_args(
            &vm(Arch::Aarch64),
            &host(true, true),
            &ArgPaths { aarch64_code: None },
            false
        )
        .is_err());
    }

    #[test]
    fn x86_64_args() {
        let p = ArgPaths { aarch64_code: None };
        let a = build_args(&vm(Arch::X86_64), &host(true, true), &p, true)
            .unwrap()
            .join(" ");
        assert!(a.contains("-accel whpx,kernel-irqchip=off -accel tcg -smp 8"));
        assert!(a.contains("file=/isos/debian.iso"));
        assert!(a.contains("scsi-cd,drive=cd0,bootindex=0"));
        assert!(a.contains("-chardev pipe,id=qmp,path=devman-qemu-deb"));
        assert_eq!(accel_label(&vm(Arch::X86_64), &host(true, true)), "WHPX");
        // No WHPX: TCG only, and labelled so.
        let a = build_args(&vm(Arch::X86_64), &host(true, false), &p, false)
            .unwrap()
            .join(" ");
        assert!(!a.contains("whpx") && a.contains("-accel tcg"));
        assert_eq!(accel_label(&vm(Arch::X86_64), &host(true, false)), "TCG");
        let a = build_args(&vm(Arch::X86_64), &host(false, true), &p, false)
            .unwrap()
            .join(" ");
        assert!(a.contains("-accel kvm -accel tcg"));
        assert!(a.contains("-qmp unix:/data/qemu-vms/deb/qmp.sock,server=on,wait=off"));
        // ISO boot needs an ISO.
        let mut no_iso = vm(Arch::X86_64);
        no_iso.iso = None;
        assert!(build_args(&no_iso, &host(true, true), &p, true).is_err());
        let mut bad = vm(Arch::X86_64);
        bad.name = "a b".into();
        assert!(build_args(&bad, &host(true, true), &p, false).is_err());
    }

    #[test]
    fn json_round_trip() {
        let mut v = vm(Arch::X86_64);
        v.disk = Disk::External(PathBuf::from("/disks/x.img"));
        let back = QemuVm::from_json(&v.to_json(), v.dir.clone()).unwrap();
        assert_eq!(back, v);
        assert!(QemuVm::from_json(r#"{"version":2}"#, v.dir.clone()).is_err());
        assert!(QemuVm::from_json(
            r#"{"version":1,"name":"../x","arch":"aarch64","disk":"managed"}"#,
            v.dir
        )
        .is_err());
    }

    #[derive(Default)]
    struct Img {
        calls: Mutex<Vec<String>>,
    }
    impl CommandRunner for Img {
        fn run_with_input(&self, _: &Path, args: &[String], _: &str) -> io::Result<Output> {
            self.calls.lock().unwrap().push(args.join(" "));
            if args[0] == "create" {
                std::fs::write(&args[3], "qcow2").unwrap();
            }
            Ok(Output::default())
        }
        fn run_streaming(
            &self,
            _: &Path,
            _: &[String],
            _: &mut dyn FnMut(&str),
        ) -> io::Result<i32> {
            Ok(0)
        }
        fn spawn_detached(&self, _: &Path, _: &[String], _: Option<&Path>) -> io::Result<()> {
            Ok(())
        }
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("devman-qemu-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn repo_create_list_delete() {
        let d = tmp("repo");
        let qdir = d.join("qemu");
        std::fs::create_dir_all(qdir.join("share")).unwrap();
        for f in ["qemu-system-aarch64", "qemu-system-x86_64", "qemu-img"] {
            std::fs::write(qdir.join(exe(f)), "").unwrap();
        }
        std::fs::write(qdir.join("share/edk2-aarch64-code.fd"), "code").unwrap();
        std::fs::write(qdir.join("share/edk2-arm-vars.fd"), "vars").unwrap();
        let inst = QemuInstall::in_dir(&qdir).unwrap();
        assert!(QemuInstall::availability(Some(&inst)).is_ready());
        assert!(!QemuInstall::availability(None).is_ready());

        let repo = QemuRepo::new(&d);
        let r = Img::default();
        let created = repo.create(&r, &inst, vm(Arch::Aarch64), 32).unwrap();
        assert!(created.disk_path().is_file());
        assert_eq!(
            std::fs::read_to_string(created.vars_path()).unwrap(),
            "vars"
        );
        assert!(r.calls.lock().unwrap()[0].ends_with("disk.qcow2 32G"));
        assert!(
            repo.create(&r, &inst, vm(Arch::Aarch64), 32).is_err(),
            "already exists"
        );

        // External disks are referenced and never deleted.
        let ext = d.join("guest.img");
        std::fs::write(&ext, "disk").unwrap();
        let mut e = vm(Arch::X86_64);
        e.name = "ext".into();
        e.disk = Disk::External(ext.clone());
        repo.create(&r, &inst, e, 0).unwrap();
        assert_eq!(
            repo.list()
                .iter()
                .map(|v| v.name.as_str())
                .collect::<Vec<_>>(),
            ["deb", "ext"]
        );
        // A VM on an external disk is not duplicated; a managed one is.
        assert!(repo.duplicate("ext", "ext2").is_err());
        assert!(!repo.root.join("ext2").exists());
        let copy = repo.duplicate("deb", "deb2").unwrap();
        assert_eq!(std::fs::read_to_string(copy.disk_path()).unwrap(), "qcow2");
        assert_eq!(copy.adb_port, None);
        assert!(repo.duplicate("deb", "deb2").is_err(), "already exists");
        let mut edit = repo.load("deb2").unwrap();
        edit.memory_mb = 2048;
        edit.adb_port = Some(5700);
        edit.disk = Disk::External(PathBuf::from("/elsewhere"));
        repo.update(&edit).unwrap();
        let back = repo.load("deb2").unwrap();
        assert_eq!((back.memory_mb, back.adb_port), (2048, Some(5700)));
        assert_eq!(
            back.disk,
            Disk::Managed,
            "the disk is not changed by an edit"
        );
        repo.delete("deb2").unwrap();
        repo.delete("ext").unwrap();
        assert!(ext.is_file());
        repo.delete("deb").unwrap();
        assert!(repo.list().is_empty());

        // A failed creation leaves nothing behind.
        let mut bad = vm(Arch::X86_64);
        bad.disk = Disk::External(PathBuf::from("relative.img"));
        assert!(repo.create(&r, &inst, bad, 0).is_err());
        assert!(!repo.root.join("deb").exists());
        assert!(repo.load("../x").is_err());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn delete_refuses_redirected_folder() {
        let d = tmp("redir");
        let repo = QemuRepo::new(&d);
        let outside = d.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let mut v = vm(Arch::X86_64);
        v.dir = outside.clone();
        std::fs::write(outside.join("vm.json"), v.to_json()).unwrap();
        std::fs::create_dir_all(&repo.root).unwrap();
        std::os::unix::fs::symlink(&outside, repo.root.join("deb")).unwrap();
        assert!(repo.delete("deb").is_err());
        assert!(outside.join("vm.json").is_file());
        std::fs::remove_dir_all(d).unwrap();
    }
}
