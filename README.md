# clnx — Linux host drivers for the VM/GPU system

`clnx` is a Rust library that implements the Linux host side of the `cdrv`
contract: libvirt domains, PCI passthrough through VFIO, memory facts and
balloon control, and the GPU tenant/session hand-over. It holds no admission
or ownership decisions; it carries out the operations its caller asks for and
reports what the host says.

The crate has no binary targets and defines no Cargo features. It is used as a
library; `examples/host_proof.rs` is a runnable example.

## Modules

| Module | Purpose |
|---|---|
| `instances` | `HostInstances` over libvirt: define, start, stop, destroy, state, lifecycle events. |
| `domain_xml` | Renders libvirt domain XML from a `cdrv::InstanceSpec` and `RenderOptions`; pure and deterministic. |
| `devices` | `HostDevices` over sysfs: PCI facts, live IOMMU groups, VFIO bind/unbind, BAR sizes and BAR shrinking. |
| `memory` | `HostMemory`: `MemAvailable`, evictable ZFS ARC, memory PSI, balloon target and stats. |
| `gpu` | `HostGpu`: desktop session unit, GPU workloads behind Argo CD, Sunshine, device-plugin restart. |
| `pressure` | Facts and wake-up sources for the live GPU ladder, including the clocked card sampler. |
| `events` | Domain lifecycle events and their translation into `cdrv::Event`. |
| `error` | `ClnxError` and `Result`. |
| `backends` | Traits for every host boundary and their real implementations. |
| `proc` (private) | Pure `/proc/meminfo`, `arcstats` and PSI parsers. |

## `cdrv` traits implemented

| Trait | Implemented by | Operations |
|---|---|---|
| `HostInstances` | `LinuxInstances<L, C>` | `list`, `define`, `start`, `stop`, `destroy`, `state`, `events` |
| `HostDevices` | `LinuxDevices<S, K, P>` | `enumerate`, `bind_passthrough`, `unbind_passthrough`, `reset` |
| `HostMemory` | `LinuxMemory<L>` | `facts`, `set_balloon`, `balloon_stats` |
| `HostGpu` | `LinuxGpu<S, K>` | `tenant_replicas`, `stop_tenant`, `start_tenant`, `sunshine_follows`, `restart_device_plugin` |

No storage trait is implemented; disks are only rendered from the spec.

## Instance driver

### `LinuxInstances`

| Item | Signature / purpose |
|---|---|
| `LinuxInstances::new` | `new(host: impl Into<String>, libvirt: L, options: RenderOptions) -> Self` |
| `with_command_runner` | Replace the `CommandRunner` (a fake in tests). |
| `with_clean_stop` | `with_clean_stop(instance, argv: Vec<String>)`: run `argv` (program first, no shell) for `StopMode::Clean` instead of the libvirt request. |
| `options` | The `RenderOptions` in use. |
| `render` | Render the spec's domain XML without defining it. |
| `stop` | `StopMode::Clean` uses the configured clean-stop command when one is set, otherwise libvirt shutdown (guest agent + ACPI); `StopMode::Hibernate` uses libvirt managed save. |
| `destroy` | The only path that calls libvirt's destroy. |

The crate never polls for lifecycle state: `events` returns a channel-backed
stream from the event source.

### `RenderOptions`

All fields are public. Defaults come from `impl Default`.

| Field | Type | Default | Meaning |
|---|---|---|---|
| `machine` | `String` | `"pc-q35-11.1"` | QEMU machine type. |
| `emulator` | `Option<String>` | `None` | Emulator path; `None` lets libvirt choose. |
| `loader` | `Option<PathBuf>` | `None` | pflash code file. |
| `nvram_template` | `Option<PathBuf>` | `None` | NVRAM template (used only with `nvram`). |
| `nvram` | `Option<PathBuf>` | `None` | Per-domain NVRAM file. |
| `opencore_iso` | `Option<PathBuf>` | `None` | OpenCore image for a macOS guest. |
| `apple_smc_osk` | `Option<String>` | `None` | AppleSMC OSK; never defaulted in this repository. |
| `cpu_model` | `Option<String>` | `None` | Custom CPU model; for macOS it is passed on the QEMU command line. |
| `mmio64_mib` | `u64` | `65536` | 64-bit MMIO window in MiB (64 GiB). |
| `console_socket` | `Option<PathBuf>` | `None` | VNC socket; `None` lets libvirt pick one. |
| `emulated_display` | `bool` | `true` | Whether to render an emulated video device. |
| `hard_limit_extra_mib` | `Option<u64>` | `Some(4096)` | Extra MiB above the memory claim for `hard_limit`; applied only when the claim does not balloon. |
| `device_roms` | `BTreeMap<DeviceAddress, PathBuf>` | empty | The option ROM a passed-through function presents, by host address: rendered as `<rom bar='on' file='...'/>` on that function's hostdev only. For a guest driver that reads the card's VBIOS from the ROM BAR, which a card the host has already posted does not expose by itself. |

### Rendering rules

- Only `InstanceKind::Vm` is accepted; other kinds return `ClnxError::Unsupported`.
- The instance id must be non-empty and free of whitespace and `< > & ' "`.
- `vcpus` defaults to 8; `Some(0)` is refused.
- A memory claim must have `min_mib >= 1` and `min_mib <= max_mib`; a fixed claim (`balloon == false`) must have `min_mib == max_mib`.
- A claim that balloons cannot be combined with passed-through devices.
- Every disk must be 4Kn (`SectorSize::FOUR_KN`), at most 25 disks are accepted, and serials are rendered when present.
- A NIC requires `nic.bridge`; the interface is rendered as a bridge tap with the declared MAC and model (default `virtio`).
- Passed-through functions are grouped by host slot, and a function may not be named twice. A slot whose function 0 is passed keeps the host's function numbers in the guest; a slot without it (a lone USB controller passed beside a card) is renumbered from function 0 in ascending order, because a guest scans a slot only when it has a function 0.
- `mmio64_mib > 0` with `InstanceClass::Desktop`, at least one passed-through device, adds the `-fw_cfg opt/ovmf/X-PciMmio64Mb` argument.
- macOS guests get SMBIOS `Apple Inc.` values, NVMe disks, PS/2 input, `vmvga`, and a balloon on `pcie.0`; passed-through functions sit on `pcie.0` without root ports.
- Windows guests get Hyper-V enlightenments, localtime clock, TPM 2.0 and a virtio-vga display.
- A guest with no passed-through device renders a migratable CPU (managed save); a guest with devices keeps the full host CPU.
- `on_reboot` defaults to `destroy` for macOS and `restart` otherwise; `on_crash` is `destroy`.
- `is_fixed(claim)` returns `!claim.balloon && claim.min_mib == claim.max_mib`.

### Event translation

`translate(&DomainEvent, &mut EventLog) -> cdrv::Event`.

| Observed `DomainEventKind` | Event kind | State | Severity | Detail |
|---|---|---|---|---|
| `Defined` | `instance.defined` | `defined` | Info | — |
| `Undefined` | `instance.undefined` | `stopped` | Info | — |
| `Started(detail)` | `instance.starting` | `starting` | Info | `detail.as_str()` |
| `Resumed` | `instance.running` | `running` | Info | — |
| `Suspended` | `instance.paused` | `paused` | Warn | `paused` |
| `Shutdown` | `instance.stopping` | `stopping` | Info | — |
| `Stopped(detail)` where `detail.is_failure()` | `instance.failed` | `failed` | Error | `detail.as_str()` |
| `Stopped(detail)` otherwise | `instance.stopped` | `stopped` | Info | `detail.as_str()` |

| Type | Values |
|---|---|
| `StartDetail` | `Booted` (`booted`), `Migrated` (`migrated`), `Restored` (`restored`), `FromSnapshot` (`from_snapshot`), `Wakeup` (`wakeup`), `Unknown` (`unknown`) |
| `StopDetail` | `Shutoff` (`shutoff`), `Destroyed` (`destroyed`), `Crashed` (`crashed`), `Saved` (`saved`), `Migrated` (`migrated`), `Failed` (`failed`), `FromSnapshot` (`from_snapshot`), `Unknown` (`unknown`) |

`StopDetail::is_failure()` is true for `Crashed` and `Failed`.
`now_timestamp()` returns the current wall clock as a `cdrv::Timestamp` and
fails only when the clock is before the Unix epoch.

## Device driver

### `LinuxDevices`

| Item | Signature / purpose |
|---|---|
| `new` | `new(sysfs, kernel, functions: Vec<DeviceAddress>, host_driver)` |
| `with_procs` | Replace the `Procs` backend. |
| `with_holder_wait` | Set how long the hand-over waits for holders (default 60 s). |
| `with_bar_limits` | `Vec<BarLimit>` to shrink before the passthrough bind; empty by default. |
| `functions` | The declared function set. |
| `bar0_size` | BAR0 size of a declared function as `Bar0Size`. |
| `enumerate` | `DeviceFacts` for every PCI device, filtered by optional class and name. |
| `bind_passthrough` | IOMMU-group check, holder wait, `vfio-pci` load, optional BAR shrink, bind. |
| `unbind_passthrough` | Unbind, clear `driver_override`, load the host driver, probe the other functions. |
| `reset` | Write `1` to the device's `reset` attribute once. |

### Behaviour details

- The bind order is every non-zero function ascending, then function 0. The
  return order is function 0 first, then the others ascending. A repeated
  return does not rebind a function the host driver already holds.
- Passthrough is refused when a declared function shares its live IOMMU group
  with an undeclared device, or when a declared function has no live group.
- The hand-over waits once, via pidfds, for processes holding the card's DRM
  nodes (or `/dev/kfd` when the host driver is `amdgpu`). Nodes are matched by
  device number, not by link name. Remaining holders are reported as
  `pid comm node`.
- Passthrough is also refused while `/sys/module/<host_driver>/refcnt` is not
  `0`, and unless `vfio-pci` reports `disable_idle_d3=Y`.
- A BAR limit is applied only to function 0, between its unbind and the vfio
  bind. The size must be a power of two supported by
  `resource<N>_resize`; the live size is re-read and a BAR still above the
  limit refuses the passthrough, returning the whole card to the host driver.
- BAR sizes are read from the kernel's `resource` table (`end - start + 1`),
  not from the length of the `resource<N>` file.

### Device types and constants

| Item | Fields / value |
|---|---|
| `BarLimit` | `bar: u8`, `mib: u64` |
| `Bar0Size` | `bytes: u64`; `gib()` returns whole GiB, `is_large()` is `bytes >= 1 GiB` |
| `CLEAR_OVERRIDE` | `"\n"` (a zero-byte write does not clear `driver_override`) |
| `DEFAULT_HOLDER_WAIT` | 60 s |
| `bdf(&DeviceAddress)` | `dddd:bb:ss.f` |
| `parse_bdf(&str)` | Parse a sysfs PCI name, `None` when malformed |
| `bar_len(sysfs, id, bar)` | Live BAR size in bytes, `0` when unused |

## Memory driver

`LinuxMemory::new(libvirt)` reads the live `/proc`;
`LinuxMemory::with_proc_root(libvirt, root)` reads a fixture tree;
`proc_root()` returns the root.

`facts()` returns `cdrv::MemoryFacts`:

| Field | Source |
|---|---|
| `available_mib` | `MemAvailable` from `meminfo`, in MiB |
| `evictable_arc_mib` | Four evictable ARC counters from `spl/kstat/zfs/arcstats`, capped at `size - c_min`; `0` when the file is absent |
| `pressure_full_avg10` | `full avg10` from `pressure/memory`; `SEVERE_PRESSURE_AVG10` (100.0) when the file or the `full` line is absent |

`set_balloon(id, target_mib)` and `balloon_stats(id)` delegate to the `Libvirt`
backend. `balloon_stats` reports the target from the domain's current memory,
the resident set as `actual_mib`, and guest free memory in 4 KiB pages.

## GPU driver

### `TenantConfig` and `DevicePlugin`

| Field | Type | Default | Meaning |
|---|---|---|---|
| `desktop_unit` | `String` | `"desktop-session.service"` | Unit owning the desktop session. |
| `sunshine_unit` | `Option<String>` | `Some("sunshine.service")` | Sunshine unit; `None` means Sunshine is part of the desktop session unit. |
| `sunshine_in_user_manager` | `bool` | `true` | Whether Sunshine is a user unit. |
| `device_plugin` | `Option<DevicePlugin>` | `None` | GPU device plugin, when present. |

`DevicePlugin` has `namespace: String`, `labels: String` and `node: String`;
it has no `Default`.

### `LinuxGpu`

`LinuxGpu::new(systemd, kube, config)` builds the driver; `config()` returns
the `TenantConfig`.

| Operation | Behaviour |
|---|---|
| `tenant_replicas` | `Desktop` returns 1; `Interactive`/`BestEffort` read the workload's replica count. |
| `stop_tenant` | `Desktop` stops `desktop_unit`; pods set Argo CD's skip-reconcile annotation, then scale to 0. |
| `start_tenant` | `Desktop` starts `desktop_unit`; pods are scaled to the given count (0 is refused) and skip-reconcile is cleared. |
| `sunshine_follows` | Start or stop the Sunshine unit according to `KernelOwner::is_host()`; does nothing when `sunshine_unit` is `None`. |
| `restart_device_plugin` | Delete the plugin's pods on this node; refuse when no plugin is configured or no pod matched. |

A pod tenant is named `name` or `namespace/name`; a name matching more than one
workload must be qualified.

## Pressure facts

### Configuration types

`PressureConfig`: `node: String`, `card: DeviceAddress`,
`broker: Option<BrokerConfig>`, `guard: Option<GuardConfig>`,
`sampler: Option<SamplerConfig>`. None of these types has a `Default`.

| Type | Fields |
|---|---|
| `BrokerConfig` | `namespace: String`, `name: String`, `port: u16` |
| `GuardConfig` | `resources: Vec<String>`, `namespace: String`, `labels: String` |
| `SamplerConfig` | `interval: Duration`, `gtt_delta_bytes: u64`, `vram_full_fraction: f64` |

The `SamplerConfig` documentation names 6 s, 64 MiB and 0.85 as the values the
conductor uses; the type itself supplies no defaults.

### Constants

| Constant | Value |
|---|---|
| `BROKER_EVENTS_PATH` | `/api/events` |
| `BROKER_STATUS_PATH` | `/running` |

### Types

| Type | Fields / methods |
|---|---|
| `CardMemory` | `vram_used: u64`, `vram_total: u64`, `gtt_used: u64`; `vram_full(fraction)` |
| `CardSample` | `memory: CardMemory`, `gtt_previous: u64`, `spilling: u32` |
| `TenantFacts` | `id: String`, `ladder: GpuLadder`, `replicas: u32`, `ready: u32` |
| `PressureFacts` | `memory: Option<CardMemory>`, `tenants: Vec<TenantFacts>`, `broker_stuck: Option<u32>`, `zero_resources: Vec<String>` |
| `Wake` | `Kubernetes`, `Broker`, `Card(CardSample)` |
| `CardSampler` | `new(config)`, `sample(Option<CardMemory>) -> Option<CardSample>` |

### Functions

| Function | Purpose |
|---|---|
| `card_memory(sysfs, card)` | Read `mem_info_vram_used`, `mem_info_vram_total` and `mem_info_gtt_used`; `None` if VRAM counters are unreadable. |
| `compute_tenants(workloads)` | Workloads with compute and a ladder rung, as `TenantFacts`. |
| `stuck_models(document)` | Count models not in state `ready` in the broker's `/running` JSON; `None` when unparseable. |
| `is_model_status_line(line)` | True for a `data:` line with `"type":"modelStatus"`. |
| `zero_resources(allocatable, resources)` | Guarded resources absent from, or reading `0` in, a node's allocatable. |
| `observe(config, sysfs, kube)` | Read all pressure facts once. |
| `watch(config, sender)` | Start the Kubernetes, broker and card-sampler sources; each event sends one `Wake`. |

`CardSampler::sample` reports a sample when the card spills (VRAM above the
full fraction and GTT growth above the noise floor), on the first reading after
a spill, and when VRAM crosses the full fraction in either direction.

The broker is addressed through its Service's cluster IP, read at each use.
`observe` fetches the status document with `curl`; `watch` streams
`/api/events` with `curl -N` from one thread, and the sampler runs on a second
thread. Kubernetes watches cover this node's GPU pods, the node object and the
broker Service's endpoint slices.

## Backends

Every host boundary is a trait with a real implementation.

| Trait | Real implementation | Methods |
|---|---|---|
| `Libvirt` | `RealLibvirt` | `define`, `start`, `shutdown`, `destroy`, `state`, `list`, `set_balloon`, `balloon_stats`, `events` |
| `DomainEventSource` | `VirshEvents`, `NoDomainEvents` | `subscribe` |
| `Sysfs` | `LinuxSysfs` | `pci_devices`, `read`, `write`, `read_link`, `file_len`, `list`, `exists` |
| `Kernel` | `LinuxKernel` | `load_module`, `module_parameter` |
| `Procs` | `LinuxProcs` | `holders`, `wait_exit` |
| `CommandRunner` | `ProcessRunner` | `run` |
| `Systemd` | `ZbusSystemd` | `unit_active`, `start_unit`, `stop_unit`, `start_user_unit`, `stop_user_unit` |
| `Kube` | `KubeClient` | `gpu_workloads`, `set_replicas`, `set_skip_reconcile`, `service_address`, `node_allocatable`, `pod_phases`, `delete_pods` |

### Constructors

| Type | Constructors |
|---|---|
| `RealLibvirt` | `system()` (`qemu:///system`), `connect(uri)`, `with_event_source(Box<dyn DomainEventSource>)` |
| `VirshEvents` | `new(uri)`; streams `virsh event --event lifecycle --loop` |
| `QemuShutdownEvents` | `new(uri)`, `subscribe()`; streams `virsh qemu-monitor-event --event SHUTDOWN --loop` |
| `NoDomainEvents` | Returns `Unsupported` from `subscribe` |
| `ZbusSystemd` | `system()`, `with_user_bus()`, `system_at(address)`, `with_job_timeout(Duration)` |
| `KubeClient` | `connect()` (Argo CD namespace `argocd`), `with_argocd_namespace(ns)` |
| `AsyncKube` | `from_client(Client)`, `service_address(ns, name)` |
| `LinuxSysfs` | `system()` (`/sys`), `new(root)`, `root()` |
| `LinuxKernel` | `system()` (`/sys`, `modprobe`), `new(sysfs_root, modprobe)`, `sysfs_root()` |
| `LinuxProcs` | `system()` (`/proc`), `new(root)`, `root()` |

### systemd job handling

`ZbusSystemd::start_unit`, `stop_unit`, `start_user_unit` and `stop_user_unit`
subscribe to `JobRemoved` before calling the manager and return only when the
job's result is `done`. Any other result, an ended signal stream, or the
deadline (default `DEFAULT_JOB_TIMEOUT`, 120 s) is an error naming the unit.
`wait_for_job` is public for callers with their own signal stream;
`JobSignal` carries `job`, `unit` and `result`.

`system_at` connects to an explicit bus address. `with_user_bus` connects to
the session bus named by `DBUS_SESSION_BUS_ADDRESS`; without it, user-unit
methods return `Unsupported`.

### Kubernetes behaviour

`KubeClient` uses the in-cluster or kubeconfig configuration of the `kube`
client. Workloads are read as dynamic `apps/v1` Deployments and StatefulSets
whose pod template requests a GPU resource. A workload is a compute tenant
when it requests a `devic.es/*` resource other than `kvm` and `vcn`, or a key
containing `gpu`; its ladder rung comes from the pod template's
`priorityClassName`. Skip-reconcile patches the Argo CD `Application` named
after the workload's namespace; a missing Application (HTTP 404) is not an
error.

## Errors

`ClnxError` distinguishes a refusal (do not retry) from a backend failure and
an invalid spec.

| Variant | Fields |
|---|---|
| `Io` | `path: PathBuf`, `source: std::io::Error` |
| `Backend` | `backend: &'static str`, `message: String` |
| `Refused` | `String` |
| `InvalidSpec` | `String` |
| `Unsupported` | `String` |
| `Clock` | `String` |

`ClnxError::io(path, source)` and `ClnxError::backend(backend, message)` build
the first two; `Result<T>` is `std::result::Result<T, ClnxError>`.

## Example

```rust
use cdrv::{
    BlockDevice, CpuClaim, GuestOs, InstanceClass, InstanceId, InstanceKind, InstanceSpec,
    MemoryClaim, SectorSize,
};
use clnx::{LinuxInstances, RealLibvirt, RenderOptions};

fn main() -> clnx::Result<()> {
    let spec = InstanceSpec {
        id: InstanceId::from("dev-vm"),
        kind: InstanceKind::Vm,
        guest_os: GuestOs::Linux,
        memory: MemoryClaim {
            min_mib: 1024,
            max_mib: 2048,
            balloon: true,
        },
        cpu: CpuClaim { quota_cores: 2.0 },
        class: InstanceClass::Dev,
        devices: Vec::new(),
        disks: vec![BlockDevice {
            path: "/srv/vms/dev-vm.img".into(),
            serial: Some("DEV-VM-DISK".to_owned()),
            sector: SectorSize::FOUR_KN,
            read_only: false,
        }],
        vcpus: Some(2),
        nic: None,
        console: false,
        identity: None,
        on_reboot: None,
    };

    let instances = LinuxInstances::new(
        "host-a",
        RealLibvirt::system()?,
        RenderOptions::default(),
    );
    print!("{}", instances.render(&spec)?);
    Ok(())
}
```

The example `host_proof` exercises the instance and memory drivers against a
live libvirt without a GPU:

```sh
cargo run --example host_proof -- qemu:///system /srv/vms/proof.img proof-guest
```

It takes a libvirt URI, an existing 4Kn disk path and a domain name, then
defines the domain from rendered XML, starts it, observes lifecycle events,
moves the balloon, managed-saves and restores it, and stops it cleanly. It
never calls `destroy`.

## Integration with `cdrv`

`Cargo.toml` depends on `cdrv` from its git repository (branch `main`) and
implements the host traits that crate defines. The `virt` 0.5.0 crate used for
libvirt has no domain-event registration binding, so `RealLibvirt` defaults to
the `virsh event` source; a different `DomainEventSource` can be injected with
`with_event_source`. The memory parsers live in this crate's private `proc`
module because they are not part of `cdrv`.

## Building and testing

The crate uses Rust edition 2024. The `virt` dependency links the libvirt
client library, so a C build of libvirt and `pkg-config` are needed; CI enters
`.ci/check-shell.nix`, which provides `pkgs.libvirt` and `pkgs.pkg-config`.

| Command | Purpose |
|---|---|
| `cargo build` | Build the library. |
| `cargo test` | Run unit and integration tests. |
| `cargo fmt --check` | Check formatting. |
| `cargo clippy` | Run lints. |
| `cargo build --example host_proof` | Build the example. |

`.ci/ccid.toml` declares one `cargo` check group with the actions `fmt`,
`test` and `clippy`. The Forgejo job `verify` runs `.ci/run-cached.sh`, which
verifies the pinned `ccid` release, renders the CI files, and runs the checks
inside the Nix shell. A second job, `portable-paths`, runs its declared check.
`deny.toml` declares the dependency-license policy (permissive licences, with
an exception for the `cdrv`, `cdct` and `clnx` crates).

Tests live in `tests/` (`devices`, `domain_xml`, `gpu`, `instances`, `memory`,
`pressure`, `qemu_events`) with snapshot fixtures in `tests/fixtures/`; unit
tests also sit beside `backends/systemd.rs` and `backends/virsh_events.rs`.
They use fakes and fixture trees (a synthetic `/sys`, a fixture `/proc`,
channel-fed events), and files under `.ci/` describe the CI jobs.

The tests do not exercise a real hypervisor, a real cluster, real sysfs
passthrough, a real GPU or real systemd units; those remain to be verified on a
host.

## License

`LGPL-3.0-only WITH LGPL-3.0-linking-exception`; see `LICENSE`.
