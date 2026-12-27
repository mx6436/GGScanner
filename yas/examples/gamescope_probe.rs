#[cfg(target_os = "linux")]
mod linux {
    // Gamescope controller diagnostic: lists gamescope instances (display,
    // PipeWire node, EIS socket, output size) and optionally captures a frame
    // or injects input into the gamescope seat.
    //
    // Usage:
    //   cargo run -p yas_core --example gamescope_probe
    //   cargo run -p yas_core --example gamescope_probe -- capture out.png
    //   cargo run -p yas_core --example gamescope_probe -- click X Y
    //   cargo run -p yas_core --example gamescope_probe -- scroll N
    //   cargo run -p yas_core --example gamescope_probe -- key c

    use yas_core::capture::{create_capturer, CaptureMethod};
    use yas_core::positioning::Rect;
    use yas_core::system_control::prepared_control;

    pub fn run() -> anyhow::Result<()> {
        let instances = yas_core::gamescope::find_instances()?;
        println!("{} gamescope instance(s):", instances.len());
        for instance in &instances {
            println!(
                "  display={}  socket={}  node={}  eis={:?}  size={}x{}",
                instance.display_no,
                instance.wayland_socket.display(),
                instance.pipewire_node_id,
                instance.eis_socket_path,
                instance.width,
                instance.height,
            );
        }

        let args: Vec<String> = std::env::args().collect();
        if args.len() < 2 || args[1] == "list" {
            return Ok(());
        }
        let instance = yas_core::gamescope::select_instance()?;
        match args[1].as_str() {
            "capture" => {
                let out = args
                    .get(2)
                    .map(String::as_str)
                    .unwrap_or("gamescope_capture.png");
                let capturer =
                    create_capturer(instance.display_no, CaptureMethod::BitBlt, false, 1.0)?;
                let image =
                    capturer.capture_rect(Rect::new(0, 0, instance.width, instance.height))?;
                image.save(out)?;
                println!("saved {out} ({}x{})", image.width(), image.height());
            },
            "click" => {
                let x: i32 = args
                    .get(2)
                    .ok_or_else(|| anyhow::anyhow!("missing X"))?
                    .parse()?;
                let y: i32 = args
                    .get(3)
                    .ok_or_else(|| anyhow::anyhow!("missing Y"))?
                    .parse()?;
                let mut control = prepared_control(instance.display_no)?;
                control.mouse_click_at(x, y)?;
                println!("clicked ({x}, {y})");
            },
            "scroll" => {
                let n: i32 = args
                    .get(2)
                    .ok_or_else(|| anyhow::anyhow!("missing N"))?
                    .parse()?;
                let mut control = prepared_control(instance.display_no)?;
                control.mouse_scroll(n, false)?;
                println!("scrolled {n}");
            },
            "key" => {
                let raw = args.get(2).ok_or_else(|| anyhow::anyhow!("missing key"))?;
                let key = match raw.as_str() {
                    "escape" => enigo::Key::Escape,
                    "return" => enigo::Key::Return,
                    other => {
                        let c = other
                            .chars()
                            .next()
                            .ok_or_else(|| anyhow::anyhow!("empty key"))?;
                        enigo::Key::Layout(c)
                    },
                };
                let mut control = prepared_control(instance.display_no)?;
                control.key_press(key)?;
                println!("pressed {raw}");
            },
            other => {
                anyhow::bail!("unknown command {other}");
            },
        }
        Ok(())
    }
}
#[cfg(target_os = "linux")]
fn main() {
    if let Err(error) = linux::run() {
        eprintln!("gamescope_probe failed: {error:#}");
        std::process::exit(1);
    }
}
#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("This diagnostic requires Linux.");
}
