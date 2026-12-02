//! The test driver: lets a script work the window by name and read what it
//! shows, from inside the process. It exists only in a build with the
//! `test-driver` feature, which no release has, and even there does nothing
//! unless `IMAPBRO_TEST_DRIVER` names a file.
//!
//! The views name what a script may want to click (`spot`, `named`) and say
//! what they show (`say`); both are remembered for the frame they were drawn
//! in, so a script sees the window as it is now. Without the feature these
//! do nothing and cost nothing.
//!
//! With the variable set, the driver listens on a port of this machine and
//! writes `{"port", "token", "pid"}` to the named file. A request is one
//! line of JSON, `{"token": …, "cmd": …}`, and so is the answer:
//! `{"ok": true, "result": …}` or `{"ok": false, "error": …}`. Clicks, wheel
//! turns and keys go the way the user's do (`Window::dispatch_event`,
//! `dispatch_keystroke`), without the real pointer or the keyboard focus of
//! the desktop. The web view of a message is a window of its own and is out
//! of reach. The client is `dev/scenarios/window.py`.

use gpui_kit::{AnyElement, IntoElement, ParentElement, SharedString, Styled};

/// Names an element that can take children (a row, a field, a box), so that
/// a script can find where it is drawn. Not for an element that is placed
/// with `absolute()`.
pub trait Spot: Styled + ParentElement + Sized {
    #[cfg(feature = "test-driver")]
    fn spot(self, name: impl Into<SharedString>) -> Self {
        self.relative().child(imp::marker(name.into()))
    }

    #[cfg(not(feature = "test-driver"))]
    fn spot(self, _name: impl Into<SharedString>) -> Self {
        self
    }
}

impl<T: Styled + ParentElement + Sized> Spot for T {}

/// Names an element that must not be given a child, such as a button, whose
/// shape depends on what is in it.
#[cfg(feature = "test-driver")]
pub fn named(name: impl Into<SharedString>, element: impl IntoElement) -> AnyElement {
    use gpui_kit::div;
    div()
        .relative()
        .flex_none()
        .child(element)
        .child(imp::marker(name.into()))
        .into_any_element()
}

#[cfg(not(feature = "test-driver"))]
pub fn named(_name: impl Into<SharedString>, element: impl IntoElement) -> AnyElement {
    element.into_any_element()
}

/// Says something the window shows in this frame, under a key: the text of
/// a note, the subject of the open message, a row of a list.
#[cfg(feature = "test-driver")]
pub fn say(key: &str, text: impl AsRef<str>) {
    imp::say(key, text.as_ref());
}

#[cfg(not(feature = "test-driver"))]
#[inline(always)]
pub fn say(_key: &str, _text: impl AsRef<str>) {}

/// Marks the start of a frame; the root view calls it first when it renders.
#[cfg(feature = "test-driver")]
pub fn frame() {
    imp::frame();
}

#[cfg(not(feature = "test-driver"))]
#[inline(always)]
pub fn frame() {}

#[cfg(feature = "test-driver")]
pub use imp::start;

#[cfg(not(feature = "test-driver"))]
pub fn start(_window: &mut gpui_kit::Window, _cx: &mut gpui_kit::App) {}

#[cfg(feature = "test-driver")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, HashMap};
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};

    use futures::StreamExt as _;
    use futures::channel::{mpsc, oneshot};
    use gpui_kit::{
        App, Bounds, IntoElement, Keystroke, Modifiers, MouseButton, MouseDownEvent,
        MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent,
        SharedString, Styled as _, TouchPhase, Window, canvas, point, px,
    };
    use serde_json::{Value as Json, json};

    /// Environment variable naming the file to write the port and token to.
    const VARIABLE: &str = "IMAPBRO_TEST_DRIVER";

    thread_local! {
        static FRAME: Cell<u64> = const { Cell::new(0) };
        static SPOTS: RefCell<HashMap<SharedString, (Bounds<Pixels>, u64)>> =
            RefCell::new(HashMap::new());
        static SAID: RefCell<BTreeMap<String, (Vec<String>, u64)>> =
            const { RefCell::new(BTreeMap::new()) };
    }

    pub fn frame() {
        FRAME.with(|frame| frame.set(frame.get() + 1));
    }

    pub fn say(key: &str, text: &str) {
        let frame = FRAME.with(Cell::get);
        SAID.with(|said| {
            let mut said = said.borrow_mut();
            let entry = said.entry(key.to_owned()).or_default();
            if entry.1 != frame {
                *entry = (Vec::new(), frame);
            }
            entry.0.push(text.to_owned());
        });
    }

    /// Fills its parent and writes down where that is when it is laid out.
    pub fn marker(name: SharedString) -> impl IntoElement {
        canvas(
            move |bounds, _, _| {
                let frame = FRAME.with(Cell::get);
                SPOTS.with(|spots| spots.borrow_mut().insert(name, (bounds, frame)));
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    fn bounds_of(name: &str) -> Option<Bounds<Pixels>> {
        let frame = FRAME.with(Cell::get);
        SPOTS.with(|spots| {
            spots
                .borrow()
                .get(name)
                .filter(|(_, at)| *at == frame)
                .map(|(bounds, _)| *bounds)
        })
    }

    struct Request {
        body: Json,
        reply: oneshot::Sender<Result<Json, String>>,
    }

    /// Starts listening, if the environment asks for it.
    pub fn start(window: &mut Window, cx: &mut App) {
        let Some(file) = std::env::var_os(VARIABLE).filter(|file| !file.is_empty()) else {
            return;
        };
        let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
            eprintln!("test driver: cannot listen");
            return;
        };
        let port = listener
            .local_addr()
            .map(|address| address.port())
            .unwrap_or(0);
        // The standard library's hasher keys come from the system's source
        // of randomness.
        let random = || {
            use std::hash::{BuildHasher as _, Hasher as _};
            std::collections::hash_map::RandomState::new()
                .build_hasher()
                .finish()
        };
        let token = format!("{:016x}{:016x}", random(), random());
        let info = json!({ "port": port, "token": token, "pid": std::process::id() });
        if let Err(error) = std::fs::write(&file, info.to_string()) {
            eprintln!("test driver: cannot write {}: {error}", file.display());
            return;
        }
        eprintln!("TEST DRIVER is on, port {port}");

        let (sender, mut requests) = mpsc::unbounded::<Request>();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let sender = sender.clone();
                let token = token.clone();
                std::thread::spawn(move || serve(&stream, &token, &sender));
            }
        });
        window
            .spawn(cx, async move |cx| {
                while let Some(request) = requests.next().await {
                    let result = cx
                        .update(|window, cx| handle(&request.body, window, cx))
                        .unwrap_or_else(|error| {
                            Err(format!("the window cannot be reached: {error:#}"))
                        });
                    let _ = request.reply.send(result);
                }
            })
            .detach();
    }

    fn serve(stream: &TcpStream, token: &str, sender: &mpsc::UnboundedSender<Request>) {
        let mut writer = stream;
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            let result = match serde_json::from_str::<Json>(&line) {
                Ok(body) if body["token"].as_str() == Some(token) => {
                    let (reply, answer) = oneshot::channel();
                    if sender.unbounded_send(Request { body, reply }).is_err() {
                        return;
                    }
                    futures::executor::block_on(answer)
                        .unwrap_or_else(|_| Err("no answer".to_owned()))
                }
                Ok(_) => Err("wrong token".to_owned()),
                Err(error) => Err(format!("not JSON: {error}")),
            };
            let answer = match result {
                Ok(result) => json!({ "ok": true, "result": result }),
                Err(error) => json!({ "ok": false, "error": error }),
            };
            if writeln!(writer, "{answer}").is_err() {
                return;
            }
        }
    }

    fn place(body: &Json) -> Result<Point<Pixels>, String> {
        if let Some(target) = body["target"].as_str() {
            let bounds =
                bounds_of(target).ok_or_else(|| format!("{target:?} is not in the window now"))?;
            // `at` picks a point inside as fractions of the size; the
            // middle if it is not given.
            let part = |index: usize| body["at"][index].as_f64().unwrap_or(0.5) as f32;
            return Ok(point(
                bounds.origin.x + bounds.size.width * part(0),
                bounds.origin.y + bounds.size.height * part(1),
            ));
        }
        match (body["x"].as_f64(), body["y"].as_f64()) {
            (Some(x), Some(y)) => Ok(point(px(x as f32), px(y as f32))),
            _ => Err("needs a target, or x and y".to_owned()),
        }
    }

    fn handle(body: &Json, window: &mut Window, cx: &mut App) -> Result<Json, String> {
        // Keys held while the pointer does something: `"mods": ["ctrl"]`.
        let held = |name: &str| {
            body["mods"]
                .as_array()
                .is_some_and(|mods| mods.iter().any(|held| held.as_str() == Some(name)))
        };
        let modifiers = Modifiers {
            control: held("ctrl"),
            shift: held("shift"),
            alt: held("alt"),
            ..Modifiers::default()
        };
        match body["cmd"].as_str().ok_or("no cmd")? {
            "ping" => Ok(json!("pong")),
            // For the scenario about what a crash leaves behind.
            "panic" => panic!("the test driver asked for a panic"),
            "state" => {
                let frame = FRAME.with(Cell::get);
                let spots: BTreeMap<String, Json> = SPOTS.with(|spots| {
                    spots
                        .borrow()
                        .iter()
                        .filter(|(_, (_, at))| *at == frame)
                        .map(|(name, (bounds, _))| {
                            let numbers = [
                                bounds.origin.x,
                                bounds.origin.y,
                                bounds.size.width,
                                bounds.size.height,
                            ]
                            .map(|pixels| f32::from(pixels).round());
                            (name.to_string(), json!(numbers))
                        })
                        .collect()
                });
                let said: BTreeMap<String, Vec<String>> = SAID.with(|said| {
                    said.borrow()
                        .iter()
                        .filter(|(_, (_, at))| *at == frame)
                        .map(|(key, (texts, _))| (key.clone(), texts.clone()))
                        .collect()
                });
                let size = window.viewport_size();
                Ok(json!({
                    "frame": frame,
                    "size": [f32::from(size.width), f32::from(size.height)],
                    "spots": spots,
                    "said": said,
                }))
            }
            "refresh" => {
                window.refresh();
                Ok(json!(true))
            }
            // What the icon in the notification area, or its menu, would
            // ask for: "show", "archive" or "quit".
            "tray" => {
                let asked = body["ask"]
                    .as_str()
                    .and_then(crate::tray::Asked::from_name)
                    .ok_or("the icon asks for no such thing")?;
                crate::tray::ask(asked);
                Ok(json!(true))
            }
            // The system's handle of the window, for looking at it from
            // outside, and whether the icon is there.
            "window" => {
                use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};
                let handle = HasWindowHandle::window_handle(&*window)
                    .map_err(|error| format!("no handle: {error}"))?;
                match handle.as_raw() {
                    RawWindowHandle::Win32(handle) => Ok(json!({
                        "hwnd": handle.hwnd.get(),
                        "tray": crate::tray::is_on(cx),
                    })),
                    _ => Err("not a window of Windows".to_owned()),
                }
            }
            "mouse" => {
                let position = place(body)?;
                let button = match body["button"].as_str() {
                    Some("right") => MouseButton::Right,
                    _ => MouseButton::Left,
                };
                let count = body["count"].as_u64().unwrap_or(1) as usize;
                let moved = PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers,
                });
                let down = PlatformInput::MouseDown(MouseDownEvent {
                    button,
                    position,
                    modifiers,
                    click_count: count,
                    first_mouse: false,
                });
                let up = PlatformInput::MouseUp(MouseUpEvent {
                    button,
                    position,
                    modifiers,
                    click_count: count,
                });
                match body["op"].as_str().unwrap_or("click") {
                    "move" => {
                        window.dispatch_event(moved, cx);
                    }
                    "down" => {
                        window.dispatch_event(moved, cx);
                        window.dispatch_event(down, cx);
                    }
                    "up" => {
                        window.dispatch_event(up, cx);
                    }
                    "click" => {
                        window.dispatch_event(moved, cx);
                        window.dispatch_event(down, cx);
                        window.dispatch_event(up, cx);
                    }
                    "wheel" => {
                        let lines = body["lines"].as_f64().unwrap_or(-3.) as f32;
                        window.dispatch_event(moved, cx);
                        window.dispatch_event(
                            PlatformInput::Scroll(ScrollEvent {
                                position,
                                delta: ScrollDelta::Lines(point(0., lines)),
                                modifiers,
                                touch_phase: TouchPhase::Moved,
                                source: Default::default(),
                            }),
                            cx,
                        );
                    }
                    other => return Err(format!("no mouse op {other:?}")),
                }
                Ok(json!([f32::from(position.x), f32::from(position.y)]))
            }
            "key" => {
                let keys = body["keys"].as_str().ok_or("no keys")?;
                for key in keys.split_whitespace() {
                    // `Keystroke::parse` wants a text that lives for ever.
                    // This is a test build; a few bytes a key do not matter.
                    let key: &'static str = Box::leak(key.to_owned().into_boxed_str());
                    let keystroke =
                        Keystroke::parse(key).map_err(|error| format!("key {key:?}: {error:?}"))?;
                    window.dispatch_keystroke(keystroke, cx);
                }
                Ok(json!(true))
            }
            "type" => {
                for character in body["text"].as_str().ok_or("no text")?.chars() {
                    let key = character.to_string();
                    window.dispatch_keystroke(
                        Keystroke {
                            modifiers: Modifiers::default(),
                            key: key.to_lowercase(),
                            key_char: Some(key),
                        },
                        cx,
                    );
                }
                Ok(json!(true))
            }
            other => Err(format!("no command {other:?}")),
        }
    }
}
