//! The app's windows (web views with pages from this program) and its icon
//! in the panel.

use std::collections::HashMap;
use std::sync::mpsc::Sender;

use gtk::gdk;
use gtk::prelude::*;
use serde_json::{Value, json};
use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopProxy, EventLoopWindowTarget};
use tao::platform::unix::{WindowBuilderExtUnix, WindowExtUnix};
use tao::window::{Icon, Window, WindowBuilder};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use wry::http::{Response, header::CONTENT_TYPE};
use wry::{WebView, WebViewBuilder, WebViewBuilderExtUnix};

use super::desktop;
use super::host::Ui;
use crate::engine::In;

const FILES: [(&str, &str, &[u8]); 4] = [
    (
        "index.html",
        "text/html; charset=utf-8",
        include_bytes!("../../ui/index.html"),
    ),
    ("app.css", "text/css; charset=utf-8", include_bytes!("../../ui/app.css")),
    (
        "app.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../../ui/app.js"),
    ),
    ("icon.png", "image/png", include_bytes!("../../ui/icon.png")),
];
/// Where the pages live.
const ORIGIN: &str = "drivon://localhost/";

struct Page {
    window: Window,
    view: WebView,
}

fn title(page: &str) -> (&'static str, f64, f64) {
    match page {
        "settings" => ("DriVon Settings", 780.0, 580.0),
        "history" => ("DriVon History", 860.0, 580.0),
        "onboarding" => ("Welcome to DriVon", 760.0, 720.0),
        _ => ("DriVon", 380.0, 420.0),
    }
}

fn icon_rgba() -> Option<(Vec<u8>, u32, u32)> {
    let p = tiny_skia::Pixmap::decode_png(FILES[3].2).ok()?;
    let (w, h) = (p.width(), p.height());
    let rgba = p
        .pixels()
        .iter()
        .flat_map(|c| {
            let c = c.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    Some((rgba, w, h))
}

pub struct Windows {
    pages: HashMap<String, Page>,
    proxy: EventLoopProxy<Ui>,
    icon: Option<Icon>,
    /// Shown to the model and in pictures of the screen: for tests only.
    visible_in_captures: bool,
}

impl Windows {
    fn show(&mut self, on: &EventLoopWindowTarget<Ui>, page: &str) {
        if !self.pages.contains_key(page) {
            match self.open(on, page) {
                Ok(p) => {
                    self.pages.insert(page.into(), p);
                }
                Err(e) => {
                    failed(&format!(
                        "DriVon could not open its window: {e}\n\nIt needs WebKitGTK. Install the package \
                         libwebkit2gtk-4.1-0 (webkit2gtk4.1 on Fedora) and start DriVon again."
                    ));
                    return;
                }
            }
        }
        let Some(p) = self.pages.get(page) else { return };
        if page == "popover" {
            place(&p.window, None);
        }
        p.window.set_visible(true);
        p.window.set_minimized(false);
        p.window.set_focus();
        take_keyboard(&p.window);
        let _ = p.view.focus();
        let _ = p.view.evaluate_script("window.shown && window.shown()");
    }

    fn open(&mut self, on: &EventLoopWindowTarget<Ui>, page: &str) -> Result<Page, String> {
        let (title, w, h) = title(page);
        let popover = page == "popover";
        let window = WindowBuilder::new()
            .with_title(title)
            .with_inner_size(LogicalSize::new(w, h))
            .with_min_inner_size(LogicalSize::new(w.min(640.0), if popover { 120.0 } else { 360.0 }))
            .with_resizable(!popover && page != "onboarding")
            .with_decorations(!popover)
            .with_always_on_top(popover)
            .with_visible(false)
            .with_window_icon(self.icon.clone())
            .with_skip_taskbar(popover)
            .build(on)
            .map_err(|e| e.to_string())?;
        if !popover {
            centre(&window);
        }
        if self.visible_in_captures {
            mark(&window);
        }
        let (proxy, name) = (self.proxy.clone(), page.to_string());
        let dark = desktop::dark();
        let view = WebViewBuilder::new()
            // Its own context, which keeps nothing: the pages store nothing.
            .with_incognito(true)
            .with_custom_protocol("drivon".into(), |_, request| {
                let path = request.uri().path().trim_start_matches('/');
                let path = if path.is_empty() { "index.html" } else { path };
                let found = FILES.iter().find(|f| f.0 == path);
                let r = Response::builder()
                    .status(if found.is_some() { 200 } else { 404 })
                    .header(CONTENT_TYPE, found.map_or("text/plain", |f| f.1))
                    .header(
                        "Content-Security-Policy",
                        "default-src 'none'; style-src 'self' 'unsafe-inline'; script-src 'self'; img-src 'self' data:",
                    )
                    .body(found.map_or(&b""[..], |f| f.2).into());
                r.unwrap_or_default()
            })
            .with_url(format!("{ORIGIN}index.html#{page}"))
            // Only the app's own pages, whatever happens inside them.
            .with_navigation_handler(|url| url.starts_with(ORIGIN))
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_background_color(if dark { (21, 23, 28, 255) } else { (255, 255, 255, 255) })
            .with_devtools(false)
            .with_ipc_handler(move |r| {
                if let Ok(v) = serde_json::from_str::<Value>(r.body()) {
                    let _ = proxy.send_event(Ui::Page(name.clone(), v));
                }
            })
            .build_gtk(window.default_vbox().ok_or("no room for the page")?)
            .map_err(|e| e.to_string())?;
        Ok(Page { window, view })
    }

    fn hide(&mut self, page: &str) {
        if page == "popover" {
            if let Some(p) = self.pages.get(page) {
                p.window.set_visible(false);
            }
        } else {
            self.pages.remove(page);
        }
    }

    /// What a page asks of its own window; the rest goes to the engine.
    fn asked(&mut self, page: &str, v: Value, engine: &Sender<In>) {
        let Some(p) = self.pages.get(page) else { return };
        match v.get("do").and_then(Value::as_str) {
            Some("size") => {
                let h = v.get("h").and_then(Value::as_f64).unwrap_or(420.0).clamp(120.0, 680.0);
                // Not `set_inner_size`: GTK takes that only for windows the
                // user can resize.
                p.window.gtk_window().set_size_request(380, h.ceil() as i32);
                place(&p.window, Some(h));
            }
            Some("close") => self.hide(page),
            _ => {
                let _ = engine.send(In::Ui(v));
            }
        }
    }
}

fn xid(w: &Window) -> Option<u32> {
    let own = w.gtk_window().window()?.downcast::<gdkx11::X11Window>().ok()?;
    Some(own.xid() as u32)
}

/// The shortcut or the click that asked for the window went to another
/// program, so the desktop would open it behind and without the keyboard. Ask
/// as a taskbar does, once the window is there.
fn take_keyboard(w: &Window) {
    let Some(id) = xid(w) else { return };
    std::thread::spawn(move || {
        if let Some(x) = desktop::x() {
            for _ in 0..5 {
                std::thread::sleep(std::time::Duration::from_millis(40));
                if x.activate(id) && x.focus_own(id) {
                    break;
                }
            }
        }
    });
}

/// Let the pictures of the screen show this window.
fn mark(w: &Window) {
    w.gtk_window().realize();
    if let (Some(id), Some(x)) = (xid(w), desktop::x()) {
        x.show_in_pictures(id);
    }
}

/// The part of the main screen apps may use: left, top, right, bottom.
fn work_area() -> Option<[i32; 4]> {
    let x = desktop::x()?;
    let first = x.monitors().first().copied()?;
    let [l, t, r, b] = [first[0], first[1], first[0] + first[2], first[1] + first[3]].map(|v| v as i32);
    // The desktop gives one area for all screens together.
    let [x, y, w, h] = x.work_area().unwrap_or([l, t, r - l, b - t]);
    Some([l.max(x), t.max(y), r.min(x + w), b.min(y + h)])
}

/// Next to the icon: under a panel at the top, over one at the bottom. `h` is
/// its height soon, in logical pixels.
fn place(w: &Window, h: Option<f64>) {
    if let (Some([_, top, right, bottom]), Some(x)) = (work_area(), desktop::x()) {
        let s = w.inner_size();
        let height = h.map_or(s.height as i32, |h| (h * w.scale_factor()).ceil() as i32);
        let gap = (12.0 * w.scale_factor()) as i32;
        let screen = x.monitors().first().map_or(0.0, |m| m[1]) as i32;
        let y = if top > screen { top + gap } else { bottom - height - gap };
        w.set_outer_position(PhysicalPosition::new(right - s.width as i32 - gap, y));
    }
}

/// In the middle, and no taller than a small laptop's screen has room for.
fn centre(w: &Window) {
    let Some([left, top, right, bottom]) = work_area() else {
        return;
    };
    let inner = w.inner_size();
    let room = (bottom - top).max(0) as u32;
    // The title bar is not known before the window is shown.
    let frame = (40.0 * w.scale_factor()) as u32;
    let height = inner.height.min(room.saturating_sub(frame));
    w.set_inner_size(PhysicalSize::new(inner.width, height));
    w.set_outer_position(PhysicalPosition::new(
        left + (right - left - inner.width as i32).max(0) / 2,
        top + (room as i32 - (height + frame) as i32).max(0) / 2,
    ));
}

/// A plain message box, for when there is no window to say it in.
pub fn failed(text: &str) {
    eprintln!("{text}");
    if gtk::init().is_err() {
        return;
    }
    let d = gtk::MessageDialog::new(
        None::<&gtk::Window>,
        gtk::DialogFlags::empty(),
        gtk::MessageType::Error,
        gtk::ButtonsType::Close,
        text,
    );
    d.set_title("DriVon");
    d.run();
    d.close();
}

fn copy_png(png: &[u8]) -> Option<()> {
    let l = gtk::gdk_pixbuf::PixbufLoader::with_type("png").ok()?;
    l.write(png).ok()?;
    l.close().ok()?;
    let c = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    c.set_image(&l.pixbuf()?);
    c.store();
    Some(())
}

struct Tray {
    icon: TrayIcon,
    talk: MenuItem,
    live: MenuItem,
    ids: Vec<(MenuId, Value)>,
}

fn tray() -> Result<Tray, String> {
    let menu = Menu::new();
    let open = MenuItem::new("Open DriVon", true, None);
    let live = MenuItem::new("Start Live", true, None);
    let stop = MenuItem::new("Stop everything", true, None);
    let talk = MenuItem::new("Hold a key to talk", false, None);
    let settings = MenuItem::new("Settings", true, None);
    let history = MenuItem::new("History", true, None);
    let quit = MenuItem::new("Quit DriVon", true, None);
    let line = PredefinedMenuItem::separator;
    menu.append_items(&[
        &open,
        &live,
        &stop,
        &line(),
        &talk,
        &line(),
        &settings,
        &history,
        &line(),
        &quit,
    ])
    .map_err(|e| e.to_string())?;
    let ids = vec![
        (open.id().clone(), json!({"do": "show", "page": "popover"})),
        (live.id().clone(), json!({"do": "toggle_live"})),
        (stop.id().clone(), json!({"do": "stop"})),
        (settings.id().clone(), json!({"do": "show", "page": "settings"})),
        (history.id().clone(), json!({"do": "show", "page": "history"})),
        (quit.id().clone(), json!({"do": "quit"})),
    ];
    let mut b = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("DriVon");
    if let Some((rgba, w, h)) = icon_rgba() {
        b = b.with_icon(tray_icon::Icon::from_rgba(rgba, w, h).map_err(|e| e.to_string())?);
    }
    Ok(Tray {
        icon: b.build().map_err(|e| e.to_string())?,
        talk,
        live,
        ids,
    })
}

/// Runs until the app quits. `engine` gets what the user asks for.
pub fn run(events: EventLoop<Ui>, engine: Sender<In>, visible_in_captures: bool) -> ! {
    let mut all = Windows {
        pages: HashMap::new(),
        proxy: events.create_proxy(),
        icon: icon_rgba().and_then(|(p, w, h)| Icon::from_rgba(p, w, h).ok()),
        visible_in_captures,
    };
    let mut tray_icon: Option<Tray> = None;
    // The last whole state, for windows opened later.
    let mut state = serde_json::Map::new();
    let mut hidden_at = std::time::Instant::now();
    events.run(move |event, on, flow| {
        *flow = ControlFlow::WaitUntil(std::time::Instant::now() + std::time::Duration::from_millis(100));
        match event {
            Event::NewEvents(StartCause::Init) => match tray() {
                Ok(t) => tray_icon = Some(t),
                Err(e) => eprintln!("no icon in the panel: {e}"),
            },
            Event::UserEvent(Ui::Publish(j)) => {
                if let Ok(Value::Object(changed)) = serde_json::from_str(&j) {
                    if let (Some(t), Some(on)) = (&tray_icon, changed.get("live").and_then(Value::as_bool)) {
                        t.live.set_text(if on { "Stop Live" } else { "Start Live" });
                    }
                    if let (Some(t), Some(l)) = (&tray_icon, changed.get("label").and_then(Value::as_str)) {
                        let tip = if l.is_empty() {
                            "DriVon".into()
                        } else {
                            format!("DriVon: {l}")
                        };
                        let _ = t.icon.set_tooltip(Some(tip));
                    }
                    state.extend(changed);
                }
                for p in all.pages.values() {
                    let _ = p.view.evaluate_script(&format!("window.state && window.state({j})"));
                }
            }
            Event::UserEvent(Ui::Show(page)) => all.show(on, &page),
            Event::UserEvent(Ui::Shortcuts(keys)) => {
                if let (Some(t), Some(k)) = (&tray_icon, keys.first()) {
                    t.talk.set_text(format!("Hold {k} to talk"));
                }
            }
            Event::UserEvent(Ui::Page(page, v)) => {
                if v.get("do").and_then(Value::as_str) == Some("ready") {
                    if let Some(p) = all.pages.get(&page) {
                        let whole = Value::Object(state.clone());
                        let _ = p
                            .view
                            .evaluate_script(&format!("window.state && window.state({whole})"));
                    }
                } else {
                    all.asked(&page, v, &engine);
                }
            }
            Event::UserEvent(Ui::CopyText(text)) => {
                let c = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
                c.set_text(&text);
                c.store(); // it stays when DriVon ends
            }
            Event::UserEvent(Ui::CopyPng(png)) => {
                if copy_png(&png).is_none() {
                    eprintln!("the picture could not be copied");
                }
            }
            Event::UserEvent(Ui::Quit) => {
                all.pages.clear();
                tray_icon = None;
                *flow = ControlFlow::Exit;
            }
            Event::WindowEvent { window_id, event, .. } => {
                let page = all
                    .pages
                    .iter()
                    .find(|(_, p)| p.window.id() == window_id)
                    .map(|(n, _)| n.clone());
                let Some(page) = page else { return };
                match event {
                    WindowEvent::CloseRequested => all.hide(&page),
                    // The keyboard can come after the page was shown.
                    WindowEvent::Focused(true) if page == "popover" => {
                        if let Some(p) = all.pages.get(&page) {
                            let _ = p.view.focus();
                            let _ = p.view.evaluate_script("window.shown && window.shown()");
                        }
                    }
                    WindowEvent::Focused(false) if page == "popover" => {
                        // A question stays until it is answered.
                        let asks = ["consent", "confirm"]
                            .iter()
                            .any(|k| state.get(*k).is_some_and(|v| !v.is_null()));
                        if !asks {
                            all.hide(&page);
                            hidden_at = std::time::Instant::now();
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        while let Ok(e) = MenuEvent::receiver().try_recv() {
            if let Some((_, v)) = tray_icon.iter().flat_map(|t| &t.ids).find(|(id, _)| *id == e.id) {
                let _ = engine.send(In::Ui(v.clone()));
            }
        }
        while let Ok(e) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = e
            {
                // The click that closed it by taking the focus is not a wish to open it.
                if hidden_at.elapsed().as_millis() > 300 {
                    all.show(on, "popover");
                }
            }
        }
    })
}
