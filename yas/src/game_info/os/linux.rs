use anyhow::{anyhow, Result};

use crate::game_info::{is_16x9, GameInfo, Platform, UI};
use crate::gamescope;

/// Locate the active gamescope instance. The whole gamescope output is the
/// game surface; window titles inside gamescope's Xwayland are not part of
/// this controller's contract.
pub fn get_game_info(_window_names: &[&str]) -> Result<GameInfo> {
    let instance = gamescope::select_instance()?;
    let rect = instance.rect();

    let eis = instance
        .eis_socket_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<missing>".to_string());
    log_info!(
        "找到 gamescope 实例: display={}, PipeWire节点={}, EIS={}, 输出={}x{}",
        "Found gamescope instance: display={}, PipeWire node={}, EIS={}, output={}x{}",
        instance.display_no,
        instance.pipewire_node_id,
        eis,
        rect.width,
        rect.height,
    );

    if rect.width <= 0 || rect.height <= 0 || !is_16x9(rect.to_rect_usize().size()) {
        log_error!(
            "gamescope 输出为 {}x{}，不是16:9比例。请用 `gamescope -W 1920 -H 1080` 等16:9输出尺寸启动游戏。\n\
             本工具仅支持16:9分辨率（如1920×1080、2560×1440、3840×2160）。",
            "gamescope output is {}x{}, which is not 16:9. Launch the game with a 16:9 gamescope output \
             (e.g. `gamescope -W 1920 -H 1080 ...`).\n\
             This tool only supports 16:9 aspect ratio (e.g. 1920x1080, 2560x1440, 3840x2160).",
            rect.width,
            rect.height,
        );
        return Err(anyhow!(
            "Unsupported gamescope output resolution {}x{}; use a 16:9 gamescope output",
            rect.width,
            rect.height
        ));
    }

    if instance.eis_socket_path.is_none() {
        log_warn!(
            "gamescope 实例 {} 未提供 EIS socket ({}-ei)，输入注入将不可用",
            "gamescope instance {} has no EIS socket ({}-ei); input injection will be unavailable",
            instance.display_no,
            instance.display_no,
        );
    }

    Ok(GameInfo {
        window: rect,
        is_cloud: false,
        ui: UI::Desktop,
        platform: Platform::Linux,
        window_id: instance.display_no,
    })
}
