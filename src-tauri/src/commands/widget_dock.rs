use tauri::WebviewWindow;

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    Reveal,
    Retract,
    Resize(u32),
}

#[tauri::command]
pub async fn update_widget_dock(window: WebviewWindow, action: Action) -> Result<(), String> {
    if window.label() != "widget" {
        return Err("forbidden".into());
    }
    on_main(&window, move |window| platform::apply(window, action)).await
}

pub async fn reveal_from_tray(window: &WebviewWindow) -> Result<bool, String> {
    on_main(window, |window| {
        if !platform::is_parked() {
            return Ok(false);
        }
        platform::reset(window)?;
        Ok(true)
    })
    .await
}

pub fn reset_after_disable(window: &WebviewWindow) {
    let widget = window.clone();
    let _ = window.run_on_main_thread(move || {
        if let Err(error) = platform::reset(&widget) {
            eprintln!("无法解除浮窗停靠：{error}");
        }
    });
}

pub fn apply_width(window: &WebviewWindow, width: u16) {
    let widget = window.clone();
    let _ = window.run_on_main_thread(move || {
        if let Err(error) = platform::resize_width(&widget, u32::from(width)) {
            eprintln!("无法更新浮窗宽度：{error}");
        }
    });
}

pub async fn reset_after_hide(window: &WebviewWindow) -> Result<(), String> {
    on_main(window, platform::reset).await
}

async fn on_main<T: Send + 'static>(
    window: &WebviewWindow,
    action: impl FnOnce(&WebviewWindow) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let widget = window.clone();
    window
        .run_on_main_thread(move || {
            let _ = sender.send(action(&widget));
        })
        .map_err(|error| error.to_string())?;
    receiver.await.map_err(|error| error.to_string())?
}

pub use platform::{attach, is_parked};

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub fn attach(_: &WebviewWindow) {}

    pub fn is_parked() -> bool {
        false
    }

    pub fn reset(_: &WebviewWindow) -> Result<(), String> {
        Ok(())
    }

    pub fn resize_width(window: &WebviewWindow, width: u32) -> Result<(), String> {
        let scale = window.scale_factor().unwrap_or(1.0);
        let height = window
            .inner_size()
            .map(|size| (f64::from(size.height) / scale).round() as u32)
            .unwrap_or(185)
            .clamp(80, 420);
        window
            .set_size(tauri::LogicalSize::new(width.clamp(240, 440), height))
            .map_err(|error| error.to_string())
    }

    pub fn apply(window: &WebviewWindow, action: Action) -> Result<(), String> {
        if let Action::Resize(height) = action {
            let state = window.state::<super::super::AppState>();
            let width = state
                .settings
                .lock()
                .map(|s| u32::from(s.widget_display.width))
                .unwrap_or(280)
                .clamp(240, 440);
            window
                .set_size(tauri::LogicalSize::new(width, height.clamp(80, 420)))
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use crate::commands::widget_glass;
    use std::{
        cell::Cell,
        sync::atomic::{AtomicBool, Ordering},
    };
    use tauri::{Emitter, Manager};

    const TAB_HEIGHT_DIP: u32 = 72;

    const WM_MOVING: u32 = 0x0216;
    const WM_EXITSIZEMOVE: u32 = 0x0232;
    const WM_NCDESTROY: u32 = 0x0082;
    const WM_DISPLAYCHANGE: u32 = 0x007e;
    const WM_SETTINGCHANGE: u32 = 0x001a;
    const SPI_SETWORKAREA: usize = 0x002f;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_NOSENDCHANGING: u32 = 0x0400;

    type Subclass = unsafe extern "system" fn(isize, u32, usize, isize, usize, usize) -> isize;

    #[link(name = "comctl32")]
    extern "system" {
        fn SetWindowSubclass(hwnd: isize, proc: Subclass, id: usize, data: usize) -> i32;
        fn RemoveWindowSubclass(hwnd: isize, proc: Subclass, id: usize) -> i32;
        fn DefSubclassProc(hwnd: isize, message: u32, wparam: usize, lparam: isize) -> isize;
    }

    #[link(name = "user32")]
    extern "system" {
        fn SetWindowPos(
            hwnd: isize,
            after: isize,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            flags: u32,
        ) -> i32;
    }

    #[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
    #[serde(rename_all = "lowercase")]
    enum Side {
        Left,
        Right,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Bounds {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    impl Bounds {
        fn from_origin_size(
            position: tauri::PhysicalPosition<i32>,
            size: tauri::PhysicalSize<u32>,
        ) -> Self {
            Self {
                left: position.x,
                top: position.y,
                right: position.x + size.width as i32,
                bottom: position.y + size.height as i32,
            }
        }

        fn width(self) -> i32 {
            self.right - self.left
        }

        fn height(self) -> i32 {
            self.bottom - self.top
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    struct Anchor {
        area: Bounds,
        side: Side,
        scale: f64,
        top: i32,
    }

    impl Anchor {
        fn px(self, dip: u32) -> i32 {
            (f64::from(dip) * self.scale).round() as i32
        }

        fn placement(self, parked: bool, width: u32, height: u32) -> Bounds {
            let width = self
                .px(if parked { 8 } else { width })
                .min(self.area.width());
            let height = self
                .px(if parked { TAB_HEIGHT_DIP } else { height })
                .min(self.area.height());
            let left = match self.side {
                Side::Left => self.area.left,
                Side::Right => self.area.right - width,
            };
            let top = self.top.clamp(self.area.top, self.area.bottom - height);
            Bounds {
                left,
                top,
                right: left + width,
                bottom: top + height,
            }
        }
    }

    #[derive(Clone, Copy)]
    struct Dock {
        anchor: Option<Anchor>,
        parked: bool,
        moving: bool,
        width: u32,
        height: u32,
    }

    impl Dock {
        const FREE: Self = Self {
            anchor: None,
            parked: false,
            moving: false,
            width: 280,
            height: 185,
        };
    }

    // The native subclass and all mutations run on the widget's UI thread.
    thread_local! {
        static DOCK: Cell<Dock> = const { Cell::new(Dock::FREE) };
    }
    static PARKED: AtomicBool = AtomicBool::new(false);

    pub fn is_parked() -> bool {
        PARKED.load(Ordering::Relaxed)
    }

    pub fn attach(window: &WebviewWindow) {
        let widget = window.clone();
        let _ = window.run_on_main_thread(move || {
            let Ok(hwnd) = widget.hwnd() else { return };
            let data = Box::into_raw(Box::new(widget));
            // The subclass owns the clone until WM_NCDESTROY.
            if unsafe { SetWindowSubclass(hwnd.0 as isize, window_message, 1, data as usize) } == 0
            {
                drop(unsafe { Box::from_raw(data) });
                eprintln!("浮窗停靠不可用：无法监听 Windows 拖动");
            }
        });
    }

    unsafe extern "system" fn window_message(
        hwnd: isize,
        message: u32,
        wparam: usize,
        lparam: isize,
        id: usize,
        data: usize,
    ) -> isize {
        if message == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, window_message, id);
            drop(Box::from_raw(data as *mut WebviewWindow));
            DOCK.set(Dock::FREE);
            PARKED.store(false, Ordering::Relaxed);
            return DefSubclassProc(hwnd, message, wparam, lparam);
        }
        let widget = &*(data as *const WebviewWindow);
        let change = if message == WM_MOVING {
            let mut dock = DOCK.get();
            if !dock.moving {
                dock.moving = true;
                DOCK.set(dock);
                let _ = widget.emit_to("widget", "widget-dock-moving", ());
            }
            None
        } else if message == WM_EXITSIZEMOVE {
            let mut dock = DOCK.get();
            if dock.moving {
                dock.moving = false;
                DOCK.set(dock);
                Some(Change::FinishDrag)
            } else {
                None
            }
        } else if message == WM_DISPLAYCHANGE
            || (message == WM_SETTINGCHANGE && wparam == SPI_SETWORKAREA)
        {
            Some(Change::Reset)
        } else {
            None
        };
        let pending = change.map(|change| (widget.clone(), change));
        let result = DefSubclassProc(hwnd, message, wparam, lparam);
        if let Some((widget, change)) = pending {
            if let Err(error) = apply_change(&widget, change) {
                eprintln!("无法更新浮窗停靠：{error}");
            }
        }
        result
    }

    fn monitor_bounds(monitor: &tauri::Monitor) -> Bounds {
        Bounds::from_origin_size(*monitor.position(), *monitor.size())
    }

    fn work_area(monitor: &tauri::Monitor) -> Bounds {
        let area = monitor.work_area();
        Bounds::from_origin_size(area.position, area.size)
    }

    fn exposed(anchor: Anchor, screen: Bounds, monitors: &[Bounds]) -> bool {
        let edge = match anchor.side {
            Side::Left if anchor.area.left == screen.left => screen.left - 1,
            Side::Right if anchor.area.right == screen.right => screen.right,
            _ => return false,
        };
        let tab = anchor.placement(true, 280, 0);
        !monitors.iter().any(|other| {
            other.left <= edge
                && edge < other.right
                && other.top < tab.bottom
                && tab.top < other.bottom
        })
    }

    fn candidate(
        window: &WebviewWindow,
        width_dip: u32,
        height: u32,
    ) -> Result<Option<Anchor>, String> {
        let cursor = window
            .cursor_position()
            .map_err(|error| error.to_string())?;
        let Some(monitor) = window
            .monitor_from_point(cursor.x, cursor.y)
            .map_err(|error| error.to_string())?
        else {
            return Ok(None);
        };
        let monitors = window
            .available_monitors()
            .map_err(|error| error.to_string())?;
        let screens: Vec<_> = monitors.iter().map(monitor_bounds).collect();
        let position = window.outer_position().map_err(|error| error.to_string())?;
        let size = window.outer_size().map_err(|error| error.to_string())?;
        let area = work_area(&monitor);
        let scale = monitor.scale_factor();
        let width = (f64::from(width_dip) * scale).round() as i32;
        let full_height = (f64::from(height) * scale).round() as i32;
        if width > area.width() || full_height > area.height() {
            return Ok(None);
        }
        let right = position.x + size.width as i32;
        let left_gap = position.x.abs_diff(area.left);
        let right_gap = right.abs_diff(area.right);
        let side = if left_gap <= right_gap {
            Side::Left
        } else {
            Side::Right
        };
        let anchor = Anchor {
            area,
            side,
            scale,
            top: position.y.clamp(area.top, area.bottom - full_height),
        };
        Ok((left_gap.min(right_gap) <= anchor.px(16) as u32
            && exposed(anchor, monitor_bounds(&monitor), &screens))
        .then_some(anchor))
    }

    fn move_window(window: &WebviewWindow, bounds: Bounds) -> Result<(), String> {
        let hwnd = window.hwnd().map_err(|error| error.to_string())?.0 as isize;
        let moved = unsafe {
            SetWindowPos(
                hwnd,
                0,
                bounds.left,
                bounds.top,
                bounds.width(),
                bounds.height(),
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSENDCHANGING,
            )
        };
        if moved == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }

    enum Change {
        FinishDrag,
        Reset,
        ResizeWidth(u32),
        Ui(Action),
    }

    pub fn apply(window: &WebviewWindow, action: Action) -> Result<(), String> {
        apply_change(window, Change::Ui(action))
    }

    pub fn reset(window: &WebviewWindow) -> Result<(), String> {
        apply_change(window, Change::Reset)
    }

    pub fn resize_width(window: &WebviewWindow, width: u32) -> Result<(), String> {
        apply_change(window, Change::ResizeWidth(width))
    }

    fn apply_change(window: &WebviewWindow, change: Change) -> Result<(), String> {
        let current = DOCK.get();
        let mut next = current;
        let mut placement = None;
        let state = window.state::<super::super::AppState>();
        let (enabled, frosted_glass, configured_width) = {
            let settings = state.settings.lock().map_err(|error| error.to_string())?;
            (
                settings.widget_display.dock_at_edge,
                settings.widget_display.frosted_glass,
                u32::from(settings.widget_display.width).clamp(240, 440),
            )
        };
        next.width = configured_width;

        match change {
            Change::FinishDrag => {
                next.anchor = if enabled {
                    candidate(window, next.width, next.height)?
                } else {
                    None
                };
                next.parked = next.anchor.is_some();
            }
            Change::Ui(Action::Reveal) => next.parked = false,
            Change::Ui(Action::Retract)
                if enabled && !current.moving && current.anchor.is_some() =>
            {
                next.parked = true;
            }
            Change::Reset if current.anchor.is_some() => {
                next.anchor = None;
                next.parked = false;
                let anchor = current.anchor.unwrap();
                let monitors = window
                    .available_monitors()
                    .map_err(|error| error.to_string())?;
                let monitor = monitors
                    .iter()
                    .find(|m| work_area(m) == anchor.area)
                    .cloned()
                    .or(window
                        .primary_monitor()
                        .map_err(|error| error.to_string())?);
                if let Some(monitor) = monitor {
                    placement = Some(
                        Anchor {
                            area: work_area(&monitor),
                            scale: monitor.scale_factor(),
                            ..anchor
                        }
                        .placement(false, next.width, next.height),
                    );
                } else {
                    placement = Some(anchor.placement(false, next.width, next.height));
                }
            }
            Change::ResizeWidth(width) => next.width = width.clamp(240, 440),
            Change::Ui(Action::Resize(height)) => next.height = height.clamp(80, 420),
            _ => return Ok(()),
        }

        let geometry_changed = next.anchor != current.anchor
            || next.parked != current.parked
            || ((next.height != current.height || next.width != current.width) && !next.parked);
        if geometry_changed && !next.moving {
            placement = placement.or_else(|| {
                next.anchor
                    .map(|anchor| anchor.placement(next.parked, next.width, next.height))
            });
        }
        let parking = next.parked && !current.parked;
        if parking {
            widget_glass::set_dock_appearance(window, true, frosted_glass)?;
        }
        DOCK.set(next);
        PARKED.store(next.parked, Ordering::Relaxed);
        let result = if let Some(bounds) = placement {
            move_window(window, bounds)
        } else if matches!(
            change,
            Change::Ui(Action::Resize(_)) | Change::ResizeWidth(_)
        ) && next.anchor.is_none()
        {
            window
                .set_size(tauri::LogicalSize::new(next.width, next.height))
                .map_err(|error| error.to_string())
        } else {
            Ok(())
        };
        if result.is_err() {
            DOCK.set(current);
            PARKED.store(current.parked, Ordering::Relaxed);
            if parking {
                let _ = widget_glass::set_dock_appearance(window, false, frosted_glass);
            }
            return result;
        }
        if current.parked && !next.parked {
            if let Err(error) = widget_glass::set_dock_appearance(window, false, frosted_glass) {
                eprintln!("无法恢复浮窗毛玻璃：{error}");
            }
        }
        if next.parked != current.parked || next.anchor.is_some() != current.anchor.is_some() {
            #[derive(Clone, serde::Serialize)]
            struct DockState {
                docked: bool,
                parked: Option<Side>,
            }
            let side = next
                .anchor
                .filter(|_| next.parked)
                .map(|anchor| anchor.side);
            let _ = window.emit_to(
                "widget",
                "widget-dock-state",
                DockState {
                    docked: next.anchor.is_some(),
                    parked: side,
                },
            );
        }
        if next.parked != current.parked {
            let widget = window.clone();
            tauri::async_runtime::spawn_blocking(move || {
                crate::set_tray_widget_label(widget.is_visible().unwrap_or(false));
            });
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn tab_stays_inside_work_area_at_mixed_dpi_and_negative_coordinates() {
            let anchor = Anchor {
                area: Bounds {
                    left: -1600,
                    top: -100,
                    right: 0,
                    bottom: 800,
                },
                side: Side::Right,
                scale: 1.5,
                top: 740,
            };
            let tab = anchor.placement(true, 280, 0);
            let panel = anchor.placement(false, 280, 185);
            let wide = anchor.placement(false, 360, 185);
            assert_eq!(
                (tab.left, tab.top, tab.width(), tab.height()),
                (-12, 692, 12, 108)
            );
            assert_eq!((panel.left, panel.bottom, panel.width()), (-420, 800, 420));
            assert_eq!((wide.left, wide.right, wide.width()), (-540, 0, 540));
        }

        #[test]
        fn neighboring_monitors_and_side_taskbars_block_docking() {
            let screen = Bounds {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            };
            let neighbor = Bounds {
                left: 1920,
                top: 200,
                right: 3200,
                bottom: 920,
            };
            let mut anchor = Anchor {
                area: screen,
                side: Side::Right,
                scale: 1.0,
                top: 180,
            };
            assert!(!exposed(anchor, screen, &[screen, neighbor]));
            anchor.top = 100;
            assert!(exposed(anchor, screen, &[screen, neighbor]));
            anchor.area.right -= 48;
            assert!(!exposed(anchor, screen, &[screen, neighbor]));
        }
    }
}
