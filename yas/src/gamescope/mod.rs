//! Gamescope controller discovery (Linux).
//!
//! A gamescope instance exposes:
//! - `$XDG_RUNTIME_DIR/gamescope-<n>`: its Wayland socket, where the
//!   `gamescope_pipewire` global advertises the PipeWire node id of the main
//!   output stream and `wl_output` advertises the output size.
//! - `$XDG_RUNTIME_DIR/gamescope-<n>-ei`: its EIS socket for libei input.
//!
//! Capture and input are addressed to the whole gamescope output, so there is
//! no native window handle and no focus/window-geometry ambiguity.

use anyhow::{anyhow, Context, Result};
use std::env;
use std::fs;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, QueueHandle};

use crate::positioning::Rect;

mod protocol {
    use wayland_backend;
    use wayland_client;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocol/gamescope-pipewire.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocol/gamescope-pipewire.xml");
}

use protocol::gamescope_pipewire::{self, GamescopePipewire};

pub const DISPLAY_ENV: &str = "GGSCANNER_GAMESCOPE_DISPLAY";

#[derive(Clone, Debug)]
pub struct GamescopeInstance {
    pub display_no: u32,
    pub wayland_socket: PathBuf,
    pub pipewire_node_id: u32,
    pub eis_socket_path: Option<PathBuf>,
    pub width: i32,
    pub height: i32,
}

impl GamescopeInstance {
    pub fn rect(&self) -> Rect<i32> {
        Rect::new(0, 0, self.width, self.height)
    }
}

#[derive(Default)]
struct Probe {
    pipewire_node_id: Option<u32>,
    width: Option<i32>,
    height: Option<i32>,
    output: Option<wl_output::WlOutput>,
    pipewire: Option<GamescopePipewire>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Probe {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "gamescope_pipewire" => {
                    state.pipewire = Some(registry.bind::<GamescopePipewire, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                },
                "wl_output" if state.output.is_none() => {
                    state.output = Some(registry.bind::<wl_output::WlOutput, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                },
                _ => {},
            }
        }
    }
}

impl Dispatch<GamescopePipewire, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &GamescopePipewire,
        event: gamescope_pipewire::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let gamescope_pipewire::Event::StreamNode { node_id } = event;
        state.pipewire_node_id = Some(node_id);
    }
}

impl Dispatch<wl_output::WlOutput, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Mode { width, height, .. } = event {
            state.width = Some(width);
            state.height = Some(height);
        }
    }
}

pub fn runtime_dir() -> PathBuf {
    if let Some(dir) = env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }))
}

fn parse_display_no(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("gamescope-")?;
    if rest.is_empty() || rest.len() > 9 || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

fn socket_path(display_no: u32) -> PathBuf {
    runtime_dir().join(format!("gamescope-{display_no}"))
}

fn eis_socket_path(socket: &Path) -> Option<PathBuf> {
    let mut name = socket.file_name()?.to_os_string();
    name.push("-ei");
    let path = socket.with_file_name(name);
    fs::symlink_metadata(&path)
        .ok()
        .filter(|m| m.file_type().is_socket())
        .map(|_| path)
}

fn probe_socket(socket: &Path, display_no: u32) -> Result<GamescopeInstance> {
    let stream = UnixStream::connect(socket)
        .with_context(|| format!("cannot connect to gamescope socket {}", socket.display()))?;
    let conn = Connection::from_socket(stream)
        .with_context(|| format!("cannot create Wayland connection for {}", socket.display()))?;
    let mut queue = conn.new_event_queue::<Probe>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());

    let mut state = Probe::default();
    queue.roundtrip(&mut state)?;
    queue.roundtrip(&mut state)?;

    let node_id = state
        .pipewire_node_id
        .ok_or_else(|| anyhow!("gamescope did not advertise a PipeWire node id"))?;
    let width = state
        .width
        .filter(|w| *w > 0)
        .ok_or_else(|| anyhow!("gamescope did not advertise a wl_output mode width"))?;
    let height = state
        .height
        .filter(|h| *h > 0)
        .ok_or_else(|| anyhow!("gamescope did not advertise a wl_output mode height"))?;

    Ok(GamescopeInstance {
        display_no,
        wayland_socket: socket.to_path_buf(),
        pipewire_node_id: node_id,
        eis_socket_path: eis_socket_path(socket),
        width,
        height,
    })
}

pub fn probe(display_no: u32) -> Result<GamescopeInstance> {
    probe_socket(&socket_path(display_no), display_no)
}

pub fn find_instances() -> Result<Vec<GamescopeInstance>> {
    let dir = runtime_dir();
    let entries = fs::read_dir(&dir)
        .with_context(|| format!("cannot read XDG runtime directory {}", dir.display()))?;
    let mut instances = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let Some(display_no) = parse_display_no(name) else {
            continue;
        };
        let Ok(meta) = entry.file_type() else {
            continue;
        };
        if !meta.is_socket() {
            continue;
        }
        let path = entry.path();
        match probe_socket(&path, display_no) {
            Ok(instance) => instances.push(instance),
            Err(e) => {
                crate::log_debug!(
                    "跳过不可用的 gamescope 实例 {}: {}",
                    "Skipping unusable gamescope instance {}: {}",
                    display_no,
                    e
                );
            },
        }
    }
    instances.sort_by_key(|i| i.display_no);
    Ok(instances)
}

pub fn select_instance() -> Result<GamescopeInstance> {
    let instances = find_instances()?;
    if let Some(raw) = env::var_os(DISPLAY_ENV).filter(|v| !v.is_empty()) {
        let raw = raw.to_string_lossy();
        let display_no: u32 = raw.trim().parse().map_err(|_| {
            anyhow!("Invalid {DISPLAY_ENV}={raw}; expected a gamescope display number")
        })?;
        return instances
            .into_iter()
            .find(|i| i.display_no == display_no)
            .ok_or_else(|| {
                anyhow!("gamescope instance {display_no} (from {DISPLAY_ENV}) is not running")
            });
    }

    match instances.len() {
        0 => Err(anyhow!(
            "No running gamescope instance found. Launch the game under gamescope \
             (e.g. `gamescope -W 1920 -H 1080 -f -- %command%`) and retry."
        )),
        1 => Ok(instances.into_iter().next().expect("length checked")),
        _ => {
            let list: Vec<String> = instances
                .iter()
                .map(|i| format!("{} ({}x{})", i.display_no, i.width, i.height))
                .collect();
            Err(anyhow!(
                "Multiple gamescope instances found: {}. Set {DISPLAY_ENV}=<display number> to select one.",
                list.join(", ")
            ))
        },
    }
}

pub fn is_alive(display_no: u32) -> bool {
    UnixStream::connect(socket_path(display_no)).is_ok()
}

pub fn any_alive() -> bool {
    let Ok(entries) = fs::read_dir(runtime_dir()) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            return false;
        };
        parse_display_no(name).is_some()
            && entry.file_type().map(|t| t.is_socket()).unwrap_or(false)
            && UnixStream::connect(entry.path()).is_ok()
    })
}

pub fn client_rect(display_no: u32) -> Result<Rect<i32>> {
    Ok(probe(display_no)?.rect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_socket_names_are_strict() {
        assert_eq!(parse_display_no("gamescope-0"), Some(0));
        assert_eq!(parse_display_no("gamescope-12"), Some(12));
        assert_eq!(parse_display_no("gamescope-0-ei"), None);
        assert_eq!(parse_display_no("gamescope-"), None);
        assert_eq!(parse_display_no("gamescope-x"), None);
        assert_eq!(parse_display_no("gamescope-1234567890"), None);
    }
}
