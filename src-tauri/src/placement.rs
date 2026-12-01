//! Place popups beside the taskbar on the monitor containing the tray icon.
//! Geometry is kept independent of Win32 so all four edges can be regression tested.
use std::mem::size_of;
use tauri::{Emitter, WebviewWindow};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowRect};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

impl Rect {
    fn width(self) -> i32 {
        (self.right - self.left).max(1)
    }
    fn height(self) -> i32 {
        (self.bottom - self.top).max(1)
    }
    fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub fn from_tray(rect: tauri::Rect, scale: f64) -> Self {
        let p = rect.position.to_physical::<i32>(scale);
        let s = rect.size.to_physical::<u32>(scale);
        Self {
            left: p.x,
            top: p.y,
            right: p.x + s.width as i32,
            bottom: p.y + s.height as i32,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Edge {
    Left,
    Top,
    Right,
    Bottom,
}

fn nearest_edge(anchor: Rect, monitor: Rect) -> Edge {
    let x = (anchor.left + anchor.right) / 2;
    let y = (anchor.top + anchor.bottom) / 2;
    [
        ((x - monitor.left).abs(), Edge::Left),
        ((y - monitor.top).abs(), Edge::Top),
        ((monitor.right - x).abs(), Edge::Right),
        ((monitor.bottom - y).abs(), Edge::Bottom),
    ]
    .into_iter()
    .min_by_key(|(distance, _)| *distance)
    .unwrap()
    .1
}

fn taskbar_edge(bar: Rect, monitor: Rect) -> Edge {
    if bar.height() > bar.width() {
        if (bar.left - monitor.left).abs() < (monitor.right - bar.right).abs() {
            Edge::Left
        } else {
            Edge::Right
        }
    } else if (bar.top - monitor.top).abs() < (monitor.bottom - bar.bottom).abs() {
        Edge::Top
    } else {
        Edge::Bottom
    }
}

unsafe extern "system" fn collect_taskbars(hwnd: HWND, data: LPARAM) -> BOOL {
    let mut class = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut class);
    let name = String::from_utf16_lossy(&class[..len.max(0) as usize]);
    if name == "Shell_TrayWnd" || name == "Shell_SecondaryTrayWnd" {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok()
            && rect.right > rect.left
            && rect.bottom > rect.top
        {
            (*(data.0 as *mut Vec<Rect>)).push(rect.into());
        }
    }
    BOOL(1)
}

struct Target {
    work: Rect,
    edge: Edge,
    scale: f64,
}

fn target(anchor: Rect) -> Result<Target, String> {
    unsafe {
        let raw = RECT {
            left: anchor.left,
            top: anchor.top,
            right: anchor.right,
            bottom: anchor.bottom,
        };
        let monitor = MonitorFromRect(&raw, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info)
            .ok()
            .map_err(|e| e.to_string())?;
        let bounds = Rect::from(info.rcMonitor);
        let mut work = Rect::from(info.rcWork);
        let mut bars = Vec::<Rect>::new();
        let _ = EnumWindows(Some(collect_taskbars), LPARAM(&mut bars as *mut _ as isize));
        let x = (anchor.left + anchor.right) / 2;
        let y = (anchor.top + anchor.bottom) / 2;
        // Work-area differences also support third-party taskbars. Shell window
        // bounds cover auto-hide bars whose work area occupies the entire screen.
        let bar = bars.into_iter().find(|b| b.contains(x, y));
        let edge = if let Some(bar) = bar {
            let edge = taskbar_edge(bar, bounds);
            match edge {
                Edge::Left => work.left = work.left.max(bar.right.min(bounds.right - 1)),
                Edge::Right => work.right = work.right.min(bar.left.max(bounds.left + 1)),
                Edge::Top => work.top = work.top.max(bar.bottom.min(bounds.bottom - 1)),
                Edge::Bottom => work.bottom = work.bottom.min(bar.top.max(bounds.top + 1)),
            }
            edge
        } else if anchor.right <= work.left && work.left > bounds.left {
            Edge::Left
        } else if anchor.left >= work.right && work.right < bounds.right {
            Edge::Right
        } else if anchor.bottom <= work.top && work.top > bounds.top {
            Edge::Top
        } else if anchor.top >= work.bottom && work.bottom < bounds.bottom {
            Edge::Bottom
        } else {
            nearest_edge(anchor, bounds)
        };
        let (mut dx, mut dy) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        Ok(Target {
            work,
            edge,
            scale: f64::from(dx.max(96)) / 96.0,
        })
    }
}

fn fit(anchor: Rect, work: Rect, edge: Edge, width: i32, height: i32, gap: i32) -> Rect {
    let gap = gap
        .min((work.width() - 1) / 2)
        .min((work.height() - 1) / 2)
        .max(0);
    let width = width.clamp(1, work.width() - 2 * gap);
    let height = height.clamp(1, work.height() - 2 * gap);
    let cx = (anchor.left + anchor.right) / 2;
    let cy = (anchor.top + anchor.bottom) / 2;
    let (x, y) = match edge {
        Edge::Left => (work.left + gap, cy - height / 2),
        Edge::Right => (work.right - gap - width, cy - height / 2),
        Edge::Top => (cx - width / 2, work.top + gap),
        Edge::Bottom => (cx - width / 2, work.bottom - gap - height),
    };
    let left = x.clamp(work.left + gap, work.right - gap - width);
    let top = y.clamp(work.top + gap, work.bottom - gap - height);
    Rect {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// Call on the UI thread. No application mutex may be held across window APIs.
pub fn place(window: &WebviewWindow, anchor: Rect, width: f64, height: f64) -> Result<(), String> {
    let target = target(anchor)?;
    let rect = fit(
        anchor,
        target.work,
        target.edge,
        (width * target.scale).round() as i32,
        (height * target.scale).round() as i32,
        (8.0 * target.scale).round() as i32,
    );
    // Move first to select the destination DPI, then set an explicit physical size.
    window
        .set_position(tauri::PhysicalPosition::new(rect.left, rect.top))
        .map_err(|e| e.to_string())?;
    window
        .set_size(tauri::PhysicalSize::new(
            rect.width() as u32,
            rect.height() as u32,
        ))
        .map_err(|e| e.to_string())
}

/// Reserve the largest submenu footprint when choosing the origin. Opening a
/// submenu must not move the parent row away from the pointer or keyboard focus.
pub fn place_menu(
    window: &WebviewWindow,
    anchor: Rect,
    width: f64,
    height: f64,
) -> Result<(), String> {
    let target = target(anchor)?;
    let full = fit(
        anchor,
        target.work,
        target.edge,
        (460.0 * target.scale).round() as i32,
        (340.0 * target.scale).round() as i32,
        (8.0 * target.scale).round() as i32,
    );
    let leftward = menu_leftward(anchor, target.work, target.edge);
    let width = ((width * target.scale).round() as i32).clamp(1, full.width());
    let height = ((height * target.scale).round() as i32).clamp(1, full.height());
    window
        .emit("tray-menu-direction", leftward)
        .map_err(|e| e.to_string())?;
    window
        .set_position(tauri::PhysicalPosition::new(
            if leftward {
                full.right - width
            } else {
                full.left
            },
            full.bottom - height,
        ))
        .map_err(|e| e.to_string())?;
    window
        .set_size(tauri::PhysicalSize::new(width as u32, height as u32))
        .map_err(|e| e.to_string())
}

fn menu_leftward(anchor: Rect, work: Rect, edge: Edge) -> bool {
    edge == Edge::Right || (edge != Edge::Left && anchor.left > (work.left + work.right) / 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_edges_stay_inside_work_area_at_multiple_dpis() {
        for scale in [1.0, 1.5, 2.0] {
            for (bar, work, edge) in [
                (
                    Rect {
                        left: 0,
                        top: 0,
                        right: 48,
                        bottom: 1080,
                    },
                    Rect {
                        left: 48,
                        top: 0,
                        right: 1920,
                        bottom: 1080,
                    },
                    Edge::Left,
                ),
                (
                    Rect {
                        left: 1872,
                        top: 0,
                        right: 1920,
                        bottom: 1080,
                    },
                    Rect {
                        left: 0,
                        top: 0,
                        right: 1872,
                        bottom: 1080,
                    },
                    Edge::Right,
                ),
                (
                    Rect {
                        left: 0,
                        top: 0,
                        right: 1920,
                        bottom: 48,
                    },
                    Rect {
                        left: 0,
                        top: 48,
                        right: 1920,
                        bottom: 1080,
                    },
                    Edge::Top,
                ),
                (
                    Rect {
                        left: 0,
                        top: 1032,
                        right: 1920,
                        bottom: 1080,
                    },
                    Rect {
                        left: 0,
                        top: 0,
                        right: 1920,
                        bottom: 1032,
                    },
                    Edge::Bottom,
                ),
            ] {
                let bounds = Rect {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                };
                assert_eq!(taskbar_edge(bar, bounds), edge);
                let rect = fit(
                    bar,
                    work,
                    edge,
                    (360.0 * scale) as i32,
                    (1600.0 * scale) as i32,
                    8,
                );
                assert!(rect.left >= work.left && rect.top >= work.top);
                assert!(rect.right <= work.right && rect.bottom <= work.bottom);
                match edge {
                    Edge::Left => assert_eq!(rect.left, work.left + 8),
                    Edge::Right => assert_eq!(rect.right, work.right - 8),
                    Edge::Top => assert_eq!(rect.top, work.top + 8),
                    Edge::Bottom => assert_eq!(rect.bottom, work.bottom - 8),
                }
            }
        }
    }
    #[test]
    fn negative_monitor_coordinates_and_corner_anchor() {
        let work = Rect {
            left: -1920,
            top: -300,
            right: 0,
            bottom: 732,
        };
        let anchor = Rect {
            left: -24,
            top: 732,
            right: 0,
            bottom: 780,
        };
        let rect = fit(anchor, work, Edge::Bottom, 720, 600, 16);
        assert_eq!(rect.right, -16);
        assert_eq!(rect.bottom, 716);
        assert!(rect.left >= work.left && rect.top >= work.top);
    }
    #[test]
    fn auto_hide_falls_back_to_closest_edge() {
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(
            nearest_edge(
                Rect {
                    left: 0,
                    top: 700,
                    right: 2,
                    bottom: 724
                },
                bounds
            ),
            Edge::Left
        );
    }

    #[test]
    fn menu_expands_into_the_screen() {
        let work = Rect {
            left: 48,
            top: 0,
            right: 1872,
            bottom: 1032,
        };
        let left = Rect {
            left: 0,
            top: 900,
            right: 48,
            bottom: 924,
        };
        let right = Rect {
            left: 1872,
            top: 900,
            right: 1920,
            bottom: 924,
        };
        assert!(!menu_leftward(left, work, Edge::Left));
        assert!(menu_leftward(right, work, Edge::Right));
        assert!(menu_leftward(right, work, Edge::Bottom));
        assert!(!menu_leftward(left, work, Edge::Top));
    }
}
