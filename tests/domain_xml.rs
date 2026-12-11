//! Domain rendering: the desktop class and the dev class.

use cdrv::{
    BlockDevice, CpuClaim, DeviceAddress, GuestOs, InstanceClass, InstanceId, InstanceKind,
    InstanceSpec, MemoryClaim, Nic, SectorSize,
};
use clnx::{RenderOptions, render_domain};

fn disk(path: &str, serial: Option<&str>) -> BlockDevice {
    BlockDevice {
        path: path.into(),
        serial: serial.map(str::to_owned),
        sector: SectorSize::FOUR_KN,
        read_only: false,
    }
}

fn card(base: u8) -> Vec<DeviceAddress> {
    (0..4)
        .map(|function| DeviceAddress {
            domain: 0,
            bus: base,
            slot: 0,
            function,
        })
        .collect()
}

fn desktop_windows() -> InstanceSpec {
    InstanceSpec {
        id: InstanceId::from("desktop-win"),
        kind: InstanceKind::Vm,
        guest_os: GuestOs::Windows,
        memory: MemoryClaim::fixed(24 * 1024),
        cpu: CpuClaim { quota_cores: 8.0 },
        class: InstanceClass::Desktop,
        devices: card(0x03),
        disks: vec![
            disk("/dev/zvol/pool/vms/desktop-win", Some("SYNTHETIC-DISK-1")),
            disk("/dev/zvol/pool/vms/desktop-win-data", None),
        ],
        vcpus: Some(8),
        nic: Some(Nic {
            mac: "52:54:00:00:00:01".to_owned(),
            model: Some("virtio".to_owned()),
            bridge: Some("vms0".to_owned()),
        }),
        console: false,
        identity: None,
        on_reboot: None,
    }
}

fn options_windows() -> RenderOptions {
    RenderOptions {
        mmio64_mib: 65_536,
        emulated_display: false,
        ..RenderOptions::default()
    }
}

fn dev_macos() -> InstanceSpec {
    InstanceSpec {
        id: InstanceId::from("dev-mac"),
        kind: InstanceKind::Vm,
        guest_os: GuestOs::MacOs,
        memory: MemoryClaim {
            min_mib: 4 * 1024,
            max_mib: 8 * 1024,
            balloon: true,
        },
        cpu: CpuClaim { quota_cores: 4.0 },
        class: InstanceClass::Dev,
        devices: Vec::new(),
        disks: vec![disk("/dev/zvol/pool/vms/dev-mac", Some("SYNTHETIC-DISK-2"))],
        vcpus: Some(4),
        nic: None,
        console: false,
        identity: None,
        on_reboot: None,
    }
}

fn options_macos() -> RenderOptions {
    RenderOptions {
        opencore_iso: Some("/images/opencore.iso".into()),
        apple_smc_osk: Some("test-osk".to_owned()),
        cpu_model: Some("Skylake-Client-v4,vendor=GenuineIntel,+invtsc,kvm=on".to_owned()),
        ..RenderOptions::default()
    }
}

#[test]
fn desktop_windows_has_vfio_the_rebar_window_and_no_balloon() {
    let xml = render_domain(&desktop_windows(), &options_windows()).unwrap();

    assert_eq!(
        xml.matches("<hostdev mode='subsystem' type='pci' managed='no'>")
            .count(),
        4
    );
    assert_eq!(xml.matches("<driver name='vfio'/>").count(), 4);
    assert!(xml.contains("<source>"));
    assert!(xml.contains("<address domain='0x0000' bus='0x03' slot='0x00' function='0x3'/>"));
    assert!(xml.contains(
        "<address type='pci' domain='0x0000' bus='0x01' slot='0x00' function='0x0' multifunction='on'/>"
    ));
    assert!(xml.contains("opt/ovmf/X-PciMmio64Mb,string=65536"));
    assert!(xml.contains("<memballoon model='none'/>"));
    assert!(!xml.contains("freePageReporting"));
    assert!(!xml.contains("<memballoon model='virtio'"));

    // Both disks are 4Kn and are virtio disks on the guest.
    assert_eq!(
        xml.matches("<blockio logical_block_size='4096' physical_block_size='4096'/>")
            .count(),
        2
    );
    assert!(xml.contains("<target dev='vda' bus='virtio'/>"));
    assert!(xml.contains("<target dev='vdb' bus='virtio'/>"));
    assert!(xml.contains("<serial>SYNTHETIC-DISK-1</serial>"));
    assert_eq!(xml.matches("<hyperv mode='custom'>").count(), 1);
    assert!(xml.contains("<tpm model='tpm-tis'>"));
}

#[test]
fn dev_macos_puts_the_balloon_on_pcie_zero_and_has_no_rebar_window() {
    let xml = render_domain(&dev_macos(), &options_macos()).unwrap();

    let balloon = xml
        .split_once("<memballoon ")
        .and_then(|(_, rest)| rest.split_once("</memballoon>"))
        .map(|(block, _)| block)
        .expect("a balloon");
    assert!(balloon.contains("model='virtio'"));
    assert!(balloon.contains("freePageReporting='on'"));
    assert!(
        balloon.contains(
            "<address type='pci' domain='0x0000' bus='0x00' slot='0x13' function='0x0'/>"
        ),
        "the macOS balloon must sit on pcie.0, got {balloon}"
    );
    assert!(!xml.contains("X-PciMmio64Mb"));
    assert!(!xml.contains("<hostdev"));
    assert!(xml.contains("<disk type='file' device='cdrom'>"));
    // macOS disks are emulated NVMe at 4096/4096 behind the OpenCore CD (bootindex 1), never SATA
    assert!(!xml.contains("rotation_rate"));
    assert!(xml.contains("<target dev='nvme0n1' bus='nvme'/>"));
    assert!(xml.contains("<serial>SYNTHETIC-DISK-2</serial>"));
    assert!(xml.contains("<blockio logical_block_size='4096' physical_block_size='4096' discard_granularity='16384'/>"));
    assert!(xml.contains("<driver name='qemu' type='raw' cache='none' io='native' discard='unmap' detect_zeroes='unmap'/>"));
    assert!(xml.contains("<controller type='nvme' index='0'>"));
    assert!(xml.contains("bus='0x00' slot='0x14' function='0x0'/>"));
    assert!(
        !xml.contains("-drive"),
        "a native libvirt disk, not command-line arguments (EPERM on the system libvirt's device cgroup)"
    );
    assert!(xml.contains("isa-applesmc,osk=test-osk"));
    assert!(xml.contains("<graphics") || xml.contains("<video>"));
}

#[test]
fn a_512e_disk_is_refused() {
    let mut spec = desktop_windows();
    spec.disks[0].sector = SectorSize {
        logical: 512,
        physical: 4096,
    };
    let error = render_domain(&spec, &options_windows()).unwrap_err();
    let text = error.to_string();
    assert!(text.contains("4Kn always"), "{text}");
}

#[test]
fn a_balloon_on_a_pinned_claim_is_refused() {
    let mut spec = desktop_windows();
    spec.memory = MemoryClaim {
        min_mib: 8 * 1024,
        max_mib: 24 * 1024,
        balloon: true,
    };
    let error = render_domain(&spec, &options_windows()).unwrap_err();
    assert!(error.to_string().contains("cannot balloon"));
}

#[test]
fn a_fixed_claim_must_really_be_fixed() {
    let mut spec = desktop_windows();
    spec.memory = MemoryClaim {
        min_mib: 8 * 1024,
        max_mib: 24 * 1024,
        balloon: false,
    };
    let error = render_domain(&spec, &options_windows()).unwrap_err();
    assert!(error.to_string().contains("min_mib == max_mib"));
}

#[test]
fn containers_are_not_libvirt_domains() {
    let mut spec = desktop_windows();
    spec.kind = InstanceKind::Container;
    let error = render_domain(&spec, &options_windows()).unwrap_err();
    assert!(error.to_string().contains("unsupported"));
}

#[test]
fn the_rebar_window_needs_a_desktop_with_devices() {
    let mut spec = desktop_windows();
    spec.class = InstanceClass::Dev;
    spec.devices.clear();
    let xml = render_domain(&spec, &options_windows()).unwrap();
    assert!(!xml.contains("X-PciMmio64Mb"));
    assert!(!xml.contains("<hostdev"));
}

#[test]
fn the_rendered_domains_match_their_snapshots() {
    assert_eq!(
        render_domain(&desktop_windows(), &options_windows()).unwrap(),
        include_str!("fixtures/desktop-windows.xml")
    );
    assert_eq!(
        render_domain(&dev_macos(), &options_macos()).unwrap(),
        include_str!("fixtures/dev-macos.xml")
    );
}

#[test]
fn spec_console_identity_and_vcpus_reach_the_xml() {
    let mut spec = desktop_windows();
    spec.console = true;
    spec.vcpus = Some(6);
    spec.identity = Some(cdrv::Smbios {
        manufacturer: "Synthetic Maker".to_owned(),
        product: "Synthetic Product".to_owned(),
        version: "1".to_owned(),
        system_uuid: None,
        board_manufacturer: None,
        board_product: None,
        board_version: None,
    });
    let xml = render_domain(&spec, &options_windows()).unwrap();
    assert!(xml.contains("<vcpu placement='static'>6</vcpu>"));
    assert!(xml.contains("<listen type='socket'/>"));
    assert!(xml.contains("Synthetic Maker"));
    assert!(xml.contains("<smbios mode='sysinfo'/>"));
}

#[test]
fn zero_vcpus_are_refused() {
    let mut spec = dev_macos();
    spec.vcpus = Some(0);
    assert!(render_domain(&spec, &options_macos()).is_err());
}

#[test]
fn a_balloon_guest_boots_at_its_max_not_its_floor() {
    let xml = render_domain(&dev_macos(), &options_macos()).unwrap();
    assert!(xml.contains("<memory unit='MiB'>8192</memory>"));
    assert!(xml.contains("<currentMemory unit='MiB'>8192</currentMemory>"));
}

#[test]
fn a_declared_macos_desktop_renders_its_identity_link_console_and_reboot_policy() {
    let mut spec = dev_macos();
    spec.nic = Some(Nic {
        mac: "52:54:00:6d:61:63".to_owned(),
        model: None,
        bridge: Some("vms0".to_owned()),
    });
    spec.console = true;
    spec.identity = Some(cdrv::Smbios {
        manufacturer: "Apple Inc.".to_owned(),
        product: "MacPro7,1".to_owned(),
        version: "1.0".to_owned(),
        system_uuid: Some("6d61636f-7468-7277-6100-0000000000d1".to_owned()),
        board_manufacturer: None,
        board_product: None,
        board_version: None,
    });
    let options = RenderOptions {
        console_socket: Some("/run/example-vnc.sock".into()),
        ..options_macos()
    };
    let xml = render_domain(&spec, &options).unwrap();
    assert!(xml.contains("<uuid>6d61636f-7468-7277-6100-0000000000d1</uuid>"));
    assert!(xml.contains("<entry name='uuid'>6d61636f-7468-7277-6100-0000000000d1</entry>"));
    assert!(xml.contains("<interface type='bridge'>"));
    assert!(xml.contains("<source bridge='vms0'/>"));
    assert!(xml.contains("<mac address='52:54:00:6d:61:63'/>"));
    assert!(xml.contains("slot='0x12' function='0x0'/>"));
    assert!(!xml.contains("<interface type='user'>"));
    assert!(xml.contains("<graphics type='vnc' socket='/run/example-vnc.sock'"));
    assert!(
        !xml.contains("port="),
        "the console is a unix socket only, never TCP"
    );
    assert!(
        xml.contains("<on_reboot>destroy</on_reboot>"),
        "macOS: a restart hangs at the AppleSMC halt"
    );
}

#[test]
fn the_reboot_policy_is_declarable_and_defaults_by_os() {
    let mac = render_domain(&dev_macos(), &options_macos()).unwrap();
    assert!(mac.contains("<on_reboot>destroy</on_reboot>"));
    let win = render_domain(&desktop_windows(), &options_windows()).unwrap();
    assert!(win.contains("<on_reboot>restart</on_reboot>"));
    let mut spec = dev_macos();
    spec.on_reboot = Some(cdrv::RebootAction::Restart);
    assert!(
        render_domain(&spec, &options_macos())
            .unwrap()
            .contains("<on_reboot>restart</on_reboot>")
    );
}

#[test]
fn a_nic_without_a_declared_link_is_refused_and_user_networking_is_gone() {
    let mut spec = desktop_windows();
    spec.nic.as_mut().unwrap().bridge = None;
    assert!(render_domain(&spec, &options_windows()).is_err());
    let xml = render_domain(&desktop_windows(), &options_windows()).unwrap();
    assert!(!xml.contains("type='user'"));
    assert!(xml.contains("<source bridge='vms0'/>"));
}

#[test]
fn a_macos_card_sits_on_pcie_zero_with_no_root_ports() {
    let mut spec = dev_macos();
    spec.class = InstanceClass::Desktop;
    spec.memory = MemoryClaim::fixed(24 * 1024);
    spec.devices = card(0x0a);
    let xml = render_domain(&spec, &options_macos()).unwrap();
    assert!(
        !xml.contains("pcie-root-port"),
        "no root ports for a macOS card: {xml}"
    );
    for function in 0..4 {
        let multifunction = if function == 0 {
            " multifunction='on'"
        } else {
            ""
        };
        assert!(
            xml.contains(&format!(
                "<address type='pci' domain='0x0000' bus='0x00' slot='0x03' function='0x{function:x}'{multifunction}/>"
            )),
            "function {function} of the card on pcie.0 slot 0x03"
        );
    }
    // Windows keeps its root port per slot
    let win = render_domain(&desktop_windows(), &options_windows()).unwrap();
    assert!(win.contains("pcie-root-port"));
}

#[test]
fn a_declared_rom_file_sits_on_its_function_only() {
    let mut spec = dev_macos();
    spec.class = InstanceClass::Desktop;
    spec.memory = MemoryClaim::fixed(24 * 1024);
    spec.devices = card(0x0a);
    let video = DeviceAddress {
        domain: 0,
        bus: 0x0a,
        slot: 0,
        function: 0,
    };
    let mut options = options_macos();
    options
        .device_roms
        .insert(video, "/srv/firmware/card.rom".into());
    // a ROM for a function this guest does not get is not rendered
    options.device_roms.insert(
        DeviceAddress {
            domain: 0,
            bus: 0x0b,
            slot: 0,
            function: 0,
        },
        "/srv/firmware/other.rom".into(),
    );
    let xml = render_domain(&spec, &options).unwrap();
    assert_eq!(
        xml.matches("<rom ").count(),
        1,
        "one ROM line, on the video function: {xml}"
    );
    let hostdev = xml
        .split("<hostdev ")
        .find(|h| h.contains("bus='0x0a' slot='0x00' function='0x0'"))
        .unwrap();
    assert!(hostdev.contains("<rom bar='on' file='/srv/firmware/card.rom'/>"));
    let source = hostdev.find("</source>").unwrap();
    let rom = hostdev.find("<rom ").unwrap();
    let address = hostdev.find("<address type='pci'").unwrap();
    assert!(
        source < rom && rom < address,
        "libvirt's order: source, rom, address"
    );
    assert!(!xml.contains("other.rom"));
    // without a ROM file nothing changes
    assert!(
        !render_domain(&spec, &options_macos())
            .unwrap()
            .contains("<rom ")
    );
}

#[test]
fn a_lone_function_of_another_slot_is_function_zero_in_the_guest() {
    let rented = DeviceAddress {
        domain: 0,
        bus: 0x0c,
        slot: 0,
        function: 3,
    };
    // macOS: the card on pcie.0 slot 0x03 keeps its numbers, the rented controller is the next slot's function 0
    let mut mac = dev_macos();
    mac.class = InstanceClass::Desktop;
    mac.memory = MemoryClaim::fixed(24 * 1024);
    mac.devices = card(0x0a);
    mac.devices.push(rented);
    let xml = render_domain(&mac, &options_macos()).unwrap();
    let hostdev = xml
        .split("<hostdev ")
        .find(|h| h.contains("bus='0x0c' slot='0x00' function='0x3'"))
        .expect("the rented controller is passed");
    assert!(
        hostdev.contains(
            "<address type='pci' domain='0x0000' bus='0x00' slot='0x04' function='0x0'/>"
        ),
        "{hostdev}"
    );
    assert!(
        xml.contains("bus='0x00' slot='0x03' function='0x3'/>"),
        "the card keeps its numbers"
    );
    // Windows: one root port per host slot, the controller is function 0 behind its own port
    let mut win = desktop_windows();
    win.devices.push(rented);
    let xml = render_domain(&win, &options_windows()).unwrap();
    let hostdev = xml
        .split("<hostdev ")
        .find(|h| h.contains("bus='0x0c' slot='0x00' function='0x3'"))
        .expect("the rented controller is passed");
    assert!(
        hostdev.contains(
            "<address type='pci' domain='0x0000' bus='0x02' slot='0x00' function='0x0'/>"
        ),
        "{hostdev}"
    );
    // two functions of a slot without its function 0: renumbered 0 (multifunction) and 1
    let mut two = desktop_windows();
    two.devices = card(0x03);
    for function in [2, 4] {
        two.devices.push(DeviceAddress {
            domain: 0,
            bus: 0x0d,
            slot: 0,
            function,
        });
    }
    let xml = render_domain(&two, &options_windows()).unwrap();
    assert!(xml.contains("bus='0x02' slot='0x00' function='0x0' multifunction='on'/>"));
    assert!(xml.contains("bus='0x02' slot='0x00' function='0x1'/>"));
}
