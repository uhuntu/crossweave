//! The `cw tray` icon and menu.
//!
//! Linux only for now: the item is a freedesktop StatusNotifierItem over D-Bus (`ksni`, pure
//! Rust, so the musl build stays static). It shows on KDE, Hyprland/waybar/quickshell bars and
//! other hosts that run a StatusNotifierWatcher; GNOME needs the AppIndicator extension. Where
//! there is no watcher, `cw tray` keeps running without an icon, as before.
//!
//! The menu mirrors the Python tray (pystray): open the workspace, quick-launch an agent in a
//! recent directory, the daily update, the server address, restart, quit.

use std::sync::Arc;

use crate::tray::TrayController;

/// Draws the CrossWeave mark (`web::ICON_SVG`: a rounded green square with a white
/// eight-spoke cross) at `size` x `size` pixels. Returns ARGB32 in network byte order,
/// which is what StatusNotifierItem's IconPixmap expects.
pub fn mark_argb32(size: u32) -> Vec<u8> {
    const SAMPLES: u32 = 4; // 4x4 supersampling per pixel for smooth edges
    const GREEN: [f32; 3] = [0x1f as f32, 0x69 as f32, 0x56 as f32];
    const WHITE: [f32; 3] = [0xf8 as f32, 0xfa as f32, 0xf8 as f32];
    // The SVG's geometry, in its 128-unit viewBox.
    const RADIUS: f32 = 28.0;
    const HALF_STROKE: f32 = 5.0;
    const SPOKES: [[f32; 4]; 4] = [
        [64.0, 26.0, 64.0, 102.0],
        [26.0, 64.0, 102.0, 64.0],
        [37.0, 37.0, 91.0, 91.0],
        [91.0, 37.0, 37.0, 91.0],
    ];

    let in_square = |x: f32, y: f32| {
        // Rounded rectangle 0..128 with corner radius RADIUS.
        let cx = x.clamp(RADIUS, 128.0 - RADIUS);
        let cy = y.clamp(RADIUS, 128.0 - RADIUS);
        (x - cx).powi(2) + (y - cy).powi(2) <= RADIUS * RADIUS
            && (0.0..=128.0).contains(&x)
            && (0.0..=128.0).contains(&y)
    };
    let on_spoke = |x: f32, y: f32| {
        // Round-capped segments: distance to the segment within half the stroke width.
        SPOKES.iter().any(|&[x1, y1, x2, y2]| {
            let (dx, dy) = (x2 - x1, y2 - y1);
            let t = (((x - x1) * dx + (y - y1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
            let (px, py) = (x1 + t * dx, y1 + t * dy);
            (x - px).powi(2) + (y - py).powi(2) <= HALF_STROKE * HALF_STROKE
        })
    };

    let scale = 128.0 / size as f32;
    let total = (SAMPLES * SAMPLES) as f32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut cover, mut white) = (0.0f32, 0.0f32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = (px as f32 + (sx as f32 + 0.5) / SAMPLES as f32) * scale;
                    let y = (py as f32 + (sy as f32 + 0.5) / SAMPLES as f32) * scale;
                    if in_square(x, y) {
                        cover += 1.0;
                        if on_spoke(x, y) {
                            white += 1.0;
                        }
                    }
                }
            }
            let alpha = cover / total;
            let mix = if cover > 0.0 { white / cover } else { 0.0 };
            let channel = |i: usize| (GREEN[i] + (WHITE[i] - GREEN[i]) * mix).round() as u8;
            out.extend_from_slice(&[
                (alpha * 255.0).round() as u8,
                channel(0),
                channel(1),
                channel(2),
            ]);
        }
    }
    out
}

/// Shows the icon and blocks until 退出 is chosen. Returns Err without blocking when the
/// desktop has no tray (no session bus, or no StatusNotifierWatcher running).
#[cfg(target_os = "linux")]
pub fn run(ctrl: Arc<TrayController>) -> Result<(), String> {
    use ksni::blocking::TrayMethods;
    use std::sync::mpsc;
    use std::time::Duration;

    let (quit_tx, quit_rx) = mpsc::channel();
    let tray = linux::CwTray { ctrl, quit_tx };
    let handle = tray.spawn().map_err(|e| e.to_string())?;
    // Labels such as the update status and the server address change on their own; redraw
    // every few seconds so an open menu or the tooltip is never far behind.
    loop {
        match quit_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if handle.update(|_| {}).is_none() {
                    break; // the tray service ended
                }
            }
        }
    }
    handle.shutdown().wait();
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn run(_ctrl: Arc<TrayController>) -> Result<(), String> {
    Err("the tray icon is only implemented on Linux so far".to_string())
}

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::thread;

    use ksni::menu::{StandardItem, SubMenu};
    use ksni::{Icon, MenuItem, ToolTip};
    use serde_json::Value;

    use crate::tray::{dir_label, TrayController};

    pub struct CwTray {
        pub ctrl: Arc<TrayController>,
        pub quit_tx: mpsc::Sender<()>,
    }

    impl CwTray {
        /// Runs `action` off the D-Bus thread: opening a window or restarting the server
        /// must not stall the bar's requests.
        fn spawn(&self, action: impl FnOnce(&TrayController) + Send + 'static) {
            let ctrl = Arc::clone(&self.ctrl);
            thread::spawn(move || action(&ctrl));
        }

        fn url_label(&self) -> String {
            let url = self.ctrl.url();
            if url.is_empty() {
                "已停止".to_string()
            } else {
                url
            }
        }
    }

    fn item(
        label: impl Into<String>,
        activate: impl Fn(&mut CwTray) + Send + 'static,
    ) -> MenuItem<CwTray> {
        StandardItem {
            label: label.into(),
            activate: Box::new(activate),
            ..Default::default()
        }
        .into()
    }

    fn info(label: String) -> MenuItem<CwTray> {
        StandardItem {
            label,
            enabled: false,
            ..Default::default()
        }
        .into()
    }

    fn launch(tool: &str, cwd: Option<&str>) -> impl Fn(&mut CwTray) + Send + 'static {
        let (tool, cwd) = (tool.to_string(), cwd.map(str::to_string));
        move |t: &mut CwTray| {
            let (tool, cwd) = (tool.clone(), cwd.clone());
            t.spawn(move |c| {
                if let Err(e) = c.launch_agent(&tool, cwd.as_deref()) {
                    eprintln!("cw tray: {tool}: {e}");
                }
            });
        }
    }

    /// Escapes `_`, which a menu label otherwise reads as an access-key marker.
    fn plain(text: &str) -> String {
        text.replace('_', "__")
    }

    impl ksni::Tray for CwTray {
        fn id(&self) -> String {
            "crossweave".into()
        }

        fn title(&self) -> String {
            "CrossWeave".into()
        }

        fn icon_pixmap(&self) -> Vec<Icon> {
            [22, 32, 48, 64]
                .into_iter()
                .map(|size| Icon {
                    width: size,
                    height: size,
                    data: super::mark_argb32(size as u32),
                })
                .collect()
        }

        fn tool_tip(&self) -> ToolTip {
            ToolTip {
                title: format!("CrossWeave ({})", self.url_label()),
                description: self.ctrl.update_status_label(),
                ..Default::default()
            }
        }

        /// A left click opens the workspace, the menu's default item in the Python tray.
        fn activate(&mut self, _x: i32, _y: i32) {
            self.spawn(|c| {
                if let Err(e) = c.open_workspace(Some(true)) {
                    eprintln!("cw tray: {e}");
                }
            });
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            let desc = self.ctrl.menu_descriptor();
            let dirs = desc.recent_dirs;
            let launchers: Vec<MenuItem<Self>> = desc
                .tools
                .iter()
                .filter_map(|t| t.get("tool").and_then(Value::as_str))
                .map(|tool| {
                    if dirs.is_empty() {
                        return item(tool, launch(tool, None));
                    }
                    let mut sub: Vec<MenuItem<Self>> = dirs
                        .iter()
                        .map(|d| item(plain(&dir_label(d)), launch(tool, Some(d))))
                        .collect();
                    sub.push(MenuItem::Separator);
                    sub.push(item("主目录 (~)", launch(tool, None)));
                    SubMenu {
                        label: plain(tool),
                        submenu: sub,
                        ..Default::default()
                    }
                    .into()
                })
                .collect();

            let updating = desc.is_updating;
            vec![
                item("打开工作台", |t: &mut Self| {
                    t.spawn(|c| {
                        let _ = c.open_workspace(Some(true));
                    })
                }),
                item("在浏览器中打开", |t: &mut Self| {
                    t.spawn(|c| {
                        let _ = c.open_workspace(Some(false));
                    })
                }),
                SubMenu {
                    label: "快速启动 Agent".into(),
                    submenu: launchers,
                    ..Default::default()
                }
                .into(),
                MenuItem::Separator,
                info(desc.update_status),
                StandardItem {
                    label: "立即更新 (cw update all)".into(),
                    enabled: !updating,
                    activate: Box::new(|t: &mut Self| t.ctrl.trigger_update_async()),
                    ..Default::default()
                }
                .into(),
                item("查看更新日志", |t: &mut Self| {
                    t.spawn(|c| {
                        let _ = c.open_update_log();
                    })
                }),
                MenuItem::Separator,
                info(format!("服务地址: {}", plain(&self.url_label()))),
                item("重启服务", |t: &mut Self| {
                    t.spawn(|c| {
                        if let Err(e) = c.restart_server() {
                            eprintln!("cw tray: {e}");
                        }
                    })
                }),
                MenuItem::Separator,
                item("退出", |t: &mut Self| {
                    let _ = t.quit_tx.send(());
                }),
            ]
        }

        /// The bar restarted or went away: keep the service, it registers again when a
        /// watcher comes back.
        fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mark_argb32;

    fn px(img: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * size + x) * 4) as usize;
        [img[i], img[i + 1], img[i + 2], img[i + 3]]
    }

    #[test]
    fn mark_has_transparent_corners_green_field_and_white_cross() {
        for size in [22, 32, 64] {
            let img = mark_argb32(size);
            assert_eq!(img.len(), (size * size * 4) as usize);
            // The rounded corner is outside the square.
            assert_eq!(px(&img, size, 0, 0)[0], 0, "corner alpha at {size}");
            // The centre lies on every spoke: opaque white.
            assert_eq!(px(&img, size, size / 2, size / 2), [255, 0xf8, 0xfa, 0xf8]);
        }
        // Between two spokes, inside the square: opaque green.
        let img = mark_argb32(64);
        assert_eq!(px(&img, 64, 22, 10), [255, 0x1f, 0x69, 0x56]);
    }
}
