//! The window: immediate mode on Direct2D. Every paint also records the clickable areas, so
//! hit-testing, keyboard focus and drawing can never disagree.
use crate::app::App;
use crate::config::{Config, EQS, Eq, MIC, NAMES, Q_MIN};
use crate::dsp::{Band, Coef, Kind, tone_bands, total_db};
use crate::hid::{Power, Set, State};
use crate::preset;
use crate::setup::Installed;
use crate::update::State as Update;
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct2D::Common::*, Direct2D::*, DirectWrite::*, Dxgi::Common::*},
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::GetClientRect},
};
use windows::core::{BOOL, HSTRING, Interface, Result, w};
use windows_numerics::Vector2;

use std::time::{Duration, Instant};

pub const SIZE: (f32, f32) = (1000.0, 664.0);

// neutral graphite, one amber accent for levels and what is switched on, and pure black only for the status screen
const BG: u32 = 0x141415;
const CARD: u32 = 0x1c1c1e;
const RAISED: u32 = 0x29292c;
const LINE: u32 = 0x303034;
const HOVER: u32 = 0x3a3a3f; // a raised control under the mouse
const PICKED: u32 = 0x4c4c52; // the chosen one of several options
const TEXT: u32 = 0xededee;
const SECOND: u32 = 0xb0b0b5;
const MUTED: u32 = 0x8c8c93;
const ACCENT: u32 = 0xf0a63a;
const ON_ACCENT: u32 = 0x1a1206;
const WARN: u32 = 0xe5705f;
/// The equalizer's colour follows frequency, warm bass to cool treble, evenly along the graph. All carry a point's dark number.
const HUES: [u32; 5] = [0xe87a62, ACCENT, 0xcbc766, 0x58bfae, 0x76a3e2];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Page {
    Mixer,
    Equalizer,
    Headset,
    Settings,
}
const PAGES: [(Page, &str); 4] = [(Page::Mixer, "Mixer"), (Page::Equalizer, "Equalizer"), (Page::Headset, "Headset"), (Page::Settings, "Settings")];

/// Everything that can be clicked, dragged or focused.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act {
    Page(Page),
    Channel(usize),
    Fader(usize),
    Master,
    MasterMute,
    Mic,
    MicMute,
    More(usize),
    FlatWhenOff,
    Plugin,
    Mute(usize),
    ChatMix,
    Lock,
    App(usize),
    EqOn,
    Point(usize),
    PointOn,
    PointKind,
    Freq,
    Gain,
    Q,
    Tone(usize),
    Boost,
    Level,
    Flat,
    Tuned,
    Presets,
    Field(usize, u8),
    /// Noise cancelling, on the base station's screen.
    Anc,
    FieldSlide(usize),
    CloseRival,
    ReplaceRival,
    Autostart,
    AutoUpdate,
    MicEq,
    /// Close this version and start the new one.
    Restart,
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Click,
    Across,
    Up,
    Graph,
    /// A slider's number. It shares the slider's `Act`, and Tab skips it, because typing works on the slider too.
    Type,
}
#[derive(Clone, Copy)]
struct Hot {
    r: D2D_RECT_F,
    act: Act,
    drag: Drag,
}

/// A program picked up from its strip. Kept by name, because the list can change while the button is down.
struct Carry {
    app: String,
    from: (f32, f32),
    /// Where it is now; none until the mouse really moves, so a click stays a click.
    at: Option<(f32, f32)>,
}

/// A number being typed. shortcut: no caret movement, selection or clipboard, add them if longer text is ever typed.
struct Edit {
    act: Act,
    text: String,
    /// Still the old number, which the first key replaces.
    fresh: bool,
}

/// Everything undo can bring back. The microphone's mute is left out on purpose: a stray Ctrl+Z must not open it.
#[derive(Clone, PartialEq)]
struct Snap {
    cfg: Config,
    mic: f32,
    fields: [u8; FIELDS.len()],
}
/// One change, and where it was made.
struct Step {
    from: Snap,
    to: Snap,
    view: (Page, usize, usize),
    act: Option<Act>,
    at: Instant,
}

/// The card of strip `n`: the master, the four channels, the microphone.
fn strip(n: usize) -> D2D_RECT_F {
    rect(24.0 + n as f32 * 160.0, 80.0, 152.0, 464.0)
}
fn channel_at(x: f32, y: f32) -> Option<usize> {
    (0..NAMES.len()).find(|c| inside(&strip(c + 1), x, y))
}

/// One headset setting: how to read it from the device state and how to write it.
struct Field {
    group: &'static str,
    label: &'static str,
    options: &'static [&'static str],
    get: fn(&State) -> u8,
    set: fn(u8) -> Set,
}
/// How long a pick is shown while the device says nothing new about it.
const HOLD: Duration = Duration::from_secs(3);
/// How long "Default tuning" is pressed until it saves instead of loads.
const LONG: Duration = Duration::from_millis(700);
const TIMES: &[&str] = &["Never", "1", "5", "10", "15", "30", "60"];
/// An empty option list means a 1..=10 slider.
const FIELDS: [Field; 14] = [
    Field { group: "Listening", label: "Noise cancelling", options: &["Off", "Transparency", "On"], get: |s| s.anc, set: Set::Anc },
    Field { group: "", label: "Transparency level", options: &[], get: |s| s.transparency, set: Set::Transparency },
    Field { group: "", label: "Hear yourself", options: &["Off", "Low", "Medium", "High"], get: |s| s.sidetone, set: Set::Sidetone },
    Field { group: "", label: "Gain", options: &["Low", "High"], get: |s| s.gain.wrapping_sub(1), set: |v| Set::Gain(v + 1) },
    Field { group: "", label: "Microphone level", options: &[], get: |s| s.mic_volume, set: Set::MicVolume },
    Field { group: "", label: "Mute light", options: &[], get: |s| s.mic_led, set: Set::MicLed },
    Field { group: "", label: "Turn off after (min)", options: TIMES, get: |s| s.auto_off, set: Set::AutoOff },
    Field { group: "Base station", label: "Output", options: &["Speakers", "Stream"], get: |s| s.output.wrapping_sub(1), set: |v| Set::Output(v + 1) },
    Field { group: "", label: "Wireless mode", options: &["Speed", "Range"], get: |s| s.radio, set: Set::Radio },
    Field { group: "", label: "Screen brightness", options: &[], get: |s| s.oled_brightness, set: Set::OledBrightness },
    Field { group: "", label: "Dim screen after (min)", options: TIMES, get: |s| s.oled_dim, set: Set::OledDim },
    Field { group: "", label: "Home screen", options: &["Detailed", "Simple"], get: |s| s.home_screen, set: Set::HomeScreen },
    Field { group: "", label: "Bluetooth at power-on", options: &["Off", "On"], get: |s| s.bt_at_power_on as u8, set: |v| Set::BtAtPowerOn(v == 1) },
    Field { group: "", label: "Game sound in calls", options: &["Keep", "\u{2212}12 dB", "Mute"], get: |s| s.bt_call, set: Set::BtCall },
];

struct Gfx {
    factory: ID2D1Factory,
    rt: ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
    /// `HUES` from the graph's left to its right.
    hues: ID2D1LinearGradientBrush,
    /// Clear at the graph's top, nearly the card at its floor.
    fade: ID2D1LinearGradientBrush,
    title: IDWriteTextFormat,
    body: IDWriteTextFormat,
    small: IDWriteTextFormat,
    mono: IDWriteTextFormat,
    icon: IDWriteTextFormat,
}

pub struct Ui {
    pub app: App,
    pub page: Page,
    pub channel: usize,
    /// The last point used. Its panel shows only while it is `chosen`.
    point: usize,
    chosen: bool,
    /// Where on a point's dot the mouse took hold of it, so the point does not jump to the cursor.
    grab: (f32, f32),
    gfx: Option<Gfx>,
    occluded: bool,
    hots: Vec<Hot>,
    hover: Option<Act>,
    held: Option<Hot>,
    pressed: Instant,
    carry: Option<Carry>,
    edit: Option<Edit>,
    /// The state when the mouse button went down.
    before: Option<Snap>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// Wheel movement not yet worth a step.
    roll: f32,
    /// Something to tell on the equalizer page, for a few seconds.
    note: Option<(&'static str, Instant)>,
    focus: Option<Act>,
    /// Headset values the user just picked, with the time and the device's value then.
    picked: [Option<(u8, Instant, u8)>; FIELDS.len()],
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}
fn inside(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}
fn rgb(c: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: (c >> 16 & 255) as f32 / 255.0, g: (c >> 8 & 255) as f32 / 255.0, b: (c & 255) as f32 / 255.0, a: 1.0 }
}
fn at(x: f32, y: f32) -> Vector2 {
    Vector2 { x, y }
}

const GRAPH: D2D_RECT_F = D2D_RECT_F { left: 64.0, top: 132.0, right: 976.0, bottom: 440.0 };
const SPAN: f32 = 14.0; // dB above and below the middle, a little more than the 12 dB range
fn graph_x(f: f32) -> f32 {
    GRAPH.left + (f / 20.0).log10() / 3.0 * (GRAPH.right - GRAPH.left)
}
fn graph_y(db: f32) -> f32 {
    GRAPH.top + (0.5 - db.clamp(-SPAN, SPAN) / SPAN / 2.0) * (GRAPH.bottom - GRAPH.top)
}
/// The colour at a frequency, the same as `Gfx::hues` has there.
fn hue(f: f32) -> u32 {
    let p = log_pos(f, 20.0, 20_000.0).clamp(0.0, 1.0) * (HUES.len() - 1) as f32;
    let i = (p as usize).min(HUES.len() - 2);
    [16, 8, 0].into_iter().fold(0, |c, bits| {
        let (a, b) = ((HUES[i] >> bits & 255) as f32, (HUES[i + 1] >> bits & 255) as f32);
        c | ((a + (b - a) * (p - i as f32)).round() as u32) << bits
    })
}
/// The dot of a point. Kinds without gain sit on the zero line.
fn dot_at(b: &Band) -> (f32, f32) {
    (graph_x(b.freq), graph_y(if b.kind.has_gain() { b.gain } else { 0.0 }))
}
/// Frequency and Q read best on a log scale.
fn log_pos(v: f32, lo: f32, hi: f32) -> f32 {
    (v / lo).ln() / (hi / lo).ln()
}
fn log_val(p: f32, lo: f32, hi: f32) -> f32 {
    lo * (hi / lo).powf(p.clamp(0.0, 1.0))
}
/// Reads a typed number, with or without its unit. `1.5k` is a frequency too.
fn parse(act: Act, s: &str) -> Option<f32> {
    let s = s.trim().to_lowercase().replace('\u{2212}', "-");
    let kilo = act == Act::Freq && s.contains('k');
    // whole Hz have no decimals, so there a comma can only group digits
    let s = if act == Act::Freq && !kilo { s.replace(',', "") } else { s.replace(',', ".") };
    let n: f32 = s.trim_end_matches(|c: char| c.is_alphabetic() || c == '%' || c == ' ').parse().ok()?;
    Some(if kilo { n * 1000.0 } else { n })
}
fn round_to(v: f32, step: f32) -> f32 {
    (v / step).round() * step
}
pub fn hz(f: f32) -> String {
    if f >= 1000.0 { format!("{:.2} kHz", f / 1000.0) } else { format!("{f:.0} Hz") }
}
fn db(v: f32) -> String {
    format!(
        "{}{:.1} dB",
        if v > 0.04 {
            "+"
        } else if v < -0.04 {
            "\u{2212}"
        } else {
            ""
        },
        v.abs()
    )
}

impl Gfx {
    unsafe fn for_window(hwnd: HWND) -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let mut rc = RECT::default();
            GetClientRect(hwnd, &mut rc)?;
            let dpi = GetDpiForWindow(hwnd) as f32;
            // software target: a third of the memory of a GPU one, and this window redraws little
            let rt = factory.CreateHwndRenderTarget(
                &D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_UNKNOWN, alphaMode: D2D1_ALPHA_MODE_UNKNOWN },
                    dpiX: dpi,
                    dpiY: dpi,
                    ..Default::default()
                },
                &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd,
                    pixelSize: D2D_SIZE_U { width: (rc.right - rc.left) as u32, height: (rc.bottom - rc.top) as u32 },
                    ..Default::default()
                },
            )?;
            Self::new(factory, rt.cast()?)
        }
    }
    unsafe fn new(factory: ID2D1Factory, rt: ID2D1RenderTarget) -> Result<Self> {
        unsafe {
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut fonts = None;
            dw.GetSystemFontCollection(&mut fonts, false)?;
            let has = |name: &HSTRING| {
                let (mut i, mut ok) = (0, BOOL(0));
                fonts.as_ref().is_some_and(|f| f.FindFamilyName(name, &mut i, &mut ok).is_ok()) && ok.as_bool()
            };
            // Windows 10 lacks the first of each pair
            let pick = |a: &str, b: &str| {
                let a = HSTRING::from(a);
                if has(&a) { a } else { HSTRING::from(b) }
            };
            let (ui, mono, icons) =
                (pick("Segoe UI Variable Text", "Segoe UI"), pick("Cascadia Mono", "Consolas"), pick("Segoe Fluent Icons", "Segoe MDL2 Assets"));
            let font = |family: &HSTRING, size, weight| -> Result<IDWriteTextFormat> {
                let f = dw.CreateTextFormat(
                    family,
                    None::<&IDWriteFontCollection>,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                f.SetTrimming(
                    &DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() },
                    &dw.CreateEllipsisTrimmingSign(&f)?,
                )?;
                Ok(f)
            };
            // made once: a repaint only sets how strong they are
            let gradient = |stops: &[D2D1_GRADIENT_STOP], x: f32, y: f32| -> Result<ID2D1LinearGradientBrush> {
                let stops = rt.CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
                let span = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: at(GRAPH.left, GRAPH.top), endPoint: at(x, y) };
                rt.CreateLinearGradientBrush(&span, None, &stops)
            };
            let across: [_; HUES.len()] = std::array::from_fn(|i| D2D1_GRADIENT_STOP { position: i as f32 / (HUES.len() - 1) as f32, color: rgb(HUES[i]) });
            let down = [(0.0, 0.0), (1.0, 0.75)].map(|(position, a)| D2D1_GRADIENT_STOP { position, color: D2D1_COLOR_F { a, ..rgb(CARD) } });
            Ok(Self {
                hues: gradient(&across, GRAPH.right, GRAPH.top)?,
                fade: gradient(&down, GRAPH.left, GRAPH.bottom)?,
                title: font(&ui, 15.0, DWRITE_FONT_WEIGHT_MEDIUM)?,
                body: font(&ui, 13.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                small: font(&ui, 12.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                mono: font(&mono, 13.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                icon: font(&icons, 16.0, DWRITE_FONT_WEIGHT_NORMAL)?,
                brush: rt.CreateSolidColorBrush(&rgb(0), None)?,
                factory,
                rt,
            })
        }
    }
    fn ink(&self, c: u32) -> &ID2D1SolidColorBrush {
        unsafe {
            self.brush.SetColor(&rgb(c));
        }
        &self.brush
    }
    fn fill(&self, r: D2D_RECT_F, radius: f32, c: u32) {
        unsafe {
            self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, self.ink(c));
        }
    }
    fn stroke(&self, r: D2D_RECT_F, radius: f32, c: u32, width: f32) {
        unsafe {
            self.rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, self.ink(c), width, None::<&ID2D1StrokeStyle>);
        }
    }
    fn line(&self, a: Vector2, b: Vector2, c: u32) {
        unsafe {
            self.rt.DrawLine(a, b, self.ink(c), 1.0, None::<&ID2D1StrokeStyle>);
        }
    }
    fn dot(&self, x: f32, y: f32, r: f32, c: u32) {
        unsafe {
            self.rt.FillEllipse(&D2D1_ELLIPSE { point: at(x, y), radiusX: r, radiusY: r }, self.ink(c));
        }
    }
    fn text(&self, s: &str, f: &IDWriteTextFormat, r: D2D_RECT_F, c: u32, align: DWRITE_TEXT_ALIGNMENT) {
        unsafe {
            let _ = f.SetTextAlignment(align);
            let u: Vec<u16> = s.encode_utf16().collect();
            self.rt.DrawText(&u, f, &r, self.ink(c), D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }
    fn left(&self, s: &str, f: &IDWriteTextFormat, r: D2D_RECT_F, c: u32) {
        self.text(s, f, r, c, DWRITE_TEXT_ALIGNMENT_LEADING)
    }
    fn mid(&self, s: &str, f: &IDWriteTextFormat, r: D2D_RECT_F, c: u32) {
        self.text(s, f, r, c, DWRITE_TEXT_ALIGNMENT_CENTER)
    }
    fn right(&self, s: &str, f: &IDWriteTextFormat, r: D2D_RECT_F, c: u32) {
        self.text(s, f, r, c, DWRITE_TEXT_ALIGNMENT_TRAILING)
    }
    /// `hues` at `opacity`.
    fn hued(&self, opacity: f32) -> &ID2D1LinearGradientBrush {
        unsafe {
            self.hues.SetOpacity(opacity);
        }
        &self.hues
    }
    /// A smooth shape through `pts` in the frequency colours: dim, fading toward `floor`, with a brighter top edge.
    fn area(&self, pts: &[Vector2], floor: f32) -> Result<()> {
        let (Some(first), Some(last)) = (pts.first(), pts.last()) else { return Ok(()) };
        unsafe {
            let path = self.factory.CreatePathGeometry()?;
            let sink = path.Open()?;
            // only the top is stroked, not the sides and the floor
            sink.SetSegmentFlags(D2D1_PATH_SEGMENT_FORCE_UNSTROKED);
            sink.BeginFigure(at(first.x, floor), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(*first);
            sink.SetSegmentFlags(D2D1_PATH_SEGMENT_NONE);
            for p in pts.windows(2) {
                let mid = at((p[0].x + p[1].x) / 2.0, (p[0].y + p[1].y) / 2.0);
                sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: p[0], point2: mid });
            }
            sink.AddLine(*last);
            sink.SetSegmentFlags(D2D1_PATH_SEGMENT_FORCE_UNSTROKED);
            sink.AddLine(at(last.x, floor));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            self.rt.FillGeometry(&path, self.hued(0.5), None::<&ID2D1Brush>);
            self.rt.FillGeometry(&path, &self.fade, None::<&ID2D1Brush>);
            self.rt.DrawGeometry(&path, self.hued(0.7), 1.5, None::<&ID2D1StrokeStyle>);
            Ok(())
        }
    }
    /// A line in `c`, or else in the frequency colours, edged dark to stay clear over the live sound.
    fn curve(&self, pts: impl Iterator<Item = Vector2>, c: Option<u32>, width: f32) -> Result<()> {
        unsafe {
            let path = self.factory.CreatePathGeometry()?;
            let sink = path.Open()?;
            for (i, p) in pts.enumerate() {
                if i == 0 { sink.BeginFigure(p, D2D1_FIGURE_BEGIN_HOLLOW) } else { sink.AddLine(p) }
            }
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            self.rt.DrawGeometry(&path, self.ink(CARD), width + 3.0, None::<&ID2D1StrokeStyle>);
            let ink: &ID2D1Brush = match c {
                Some(c) => self.ink(c),
                None => self.hued(1.0),
            };
            self.rt.DrawGeometry(&path, ink, width, None::<&ID2D1StrokeStyle>);
            Ok(())
        }
    }
}

/// What the window procedure must do after the borrow of `Ui` ends.
pub enum After {
    Nothing,
    AppMenu(usize),
    /// The programs of a channel that do not fit in its strip.
    MoreMenu(usize),
    Presets,
    /// Install or remove the plug-in, with admin rights.
    Plugin,
    /// Put the equalizer into the microphone or take it out, with admin rights.
    MicEq,
    Restart,
}

impl Ui {
    pub fn new(app: App) -> Self {
        Self {
            app,
            page: Page::Mixer,
            channel: 0,
            point: 0,
            chosen: false,
            grab: (0.0, 0.0),
            gfx: None,
            occluded: false,
            hots: vec![],
            hover: None,
            held: None,
            pressed: Instant::now(),
            carry: None,
            edit: None,
            before: None,
            undo: vec![],
            redo: vec![],
            roll: 0.0,
            note: None,
            focus: None,
            picked: [None; FIELDS.len()],
        }
    }
    pub fn drop_gfx(&mut self) {
        self.gfx = None;
    }
    /// Direct2D shows nothing while the display sleeps. True once when the window can be seen again.
    pub fn revealed(&mut self) -> bool {
        let hidden = self
            .gfx
            .as_ref()
            .and_then(|g| g.rt.cast::<ID2D1HwndRenderTarget>().ok())
            .is_some_and(|t| unsafe { t.CheckWindowState() } == D2D1_WINDOW_STATE_OCCLUDED);
        std::mem::replace(&mut self.occluded, hidden) && !hidden
    }

    pub fn paint(&mut self, hwnd: HWND) {
        if self.gfx.is_none() {
            self.gfx = unsafe { Gfx::for_window(hwnd) }
                .inspect_err(|_e| {
                    #[cfg(debug_assertions)]
                    eprintln!("drawing: {_e}");
                })
                .ok();
        }
        let Some(g) = self.gfx.take() else { return };
        self.hots.clear();
        unsafe {
            g.rt.BeginDraw();
            g.rt.Clear(Some(&rgb(BG)));
        }
        self.header(&g);
        match self.page {
            Page::Mixer => self.mixer(&g),
            Page::Equalizer => self.equalizer(&g),
            Page::Headset => self.headset(&g),
            Page::Settings => self.settings(&g),
        }
        // a number being typed has its own outline
        if let Some(h) = self.focus.filter(|_| self.edit.is_none()).and_then(|f| self.hots.iter().find(|h| h.act == f)) {
            g.stroke(rect(h.r.left - 2.0, h.r.top - 2.0, h.r.right - h.r.left + 4.0, h.r.bottom - h.r.top + 4.0), 10.0, TEXT, 1.5);
        }
        // a lost target is rebuilt on the next paint
        match unsafe { g.rt.EndDraw(None, None) } {
            Ok(()) => self.gfx = Some(g),
            Err(_e) => {
                #[cfg(debug_assertions)]
                eprintln!("drawing: {_e}");
            }
        }
    }

    fn hot(&mut self, r: D2D_RECT_F, act: Act, drag: Drag) -> bool {
        self.hots.push(Hot { r, act, drag });
        self.hover == Some(act) || self.held.is_some_and(|h| h.act == act)
    }

    // ---- shared controls ----

    fn button(&mut self, g: &Gfx, r: D2D_RECT_F, label: &str, act: Act, on: bool) {
        let over = self.hot(r, act, Drag::Click);
        g.fill(
            r,
            8.0,
            if on {
                ACCENT
            } else if over {
                HOVER
            } else {
                RAISED
            },
        );
        g.mid(label, &g.small, r, if on { ON_ACCENT } else { TEXT });
    }

    fn switch(&mut self, g: &Gfx, x: f32, y: f32, act: Act, on: bool) {
        let r = rect(x, y, 40.0, 24.0);
        let over = self.hot(r, act, Drag::Click);
        g.fill(
            r,
            12.0,
            if on {
                ACCENT
            } else if over {
                HOVER
            } else {
                RAISED
            },
        );
        g.dot(if on { x + 28.0 } else { x + 12.0 }, y + 12.0, 8.0, if on { ON_ACCENT } else { SECOND });
    }

    /// `from` is where the fill starts: 0 for amounts, 0.5 for plus/minus controls.
    fn slider(&mut self, g: &Gfx, x: f32, y: f32, w: f32, act: Act, from: f32) {
        let over = self.hot(rect(x - 8.0, y - 12.0, w + 16.0, 24.0), act, Drag::Across);
        let p = self.value(act).clamp(0.0, 1.0);
        g.fill(rect(x, y - 2.0, w, 4.0), 2.0, LINE);
        let (a, b) = (p.min(from), p.max(from));
        if b - a > 0.002 {
            g.fill(rect(x + a * w, y - 2.0, (b - a) * w, 4.0), 2.0, ACCENT);
        }
        g.dot(x + p * w, y, if over { 8.0 } else { 7.0 }, TEXT);
    }

    /// A slider's number, which can be clicked and typed over. Draw it after the slider, whose area the focus ring takes.
    fn number(&mut self, g: &Gfx, r: D2D_RECT_F, act: Act, val: &str, c: u32, align: DWRITE_TEXT_ALIGNMENT) {
        let over = self.hot(r, act, Drag::Type);
        let inner = rect(r.left + 8.0, r.top, r.right - r.left - 16.0, r.bottom - r.top);
        if let Some(e) = self.edit.as_ref().filter(|e| e.act == act) {
            g.fill(r, 6.0, if e.fresh { PICKED } else { BG });
            g.stroke(r, 6.0, ACCENT, 1.0);
            g.right(&e.text, &g.mono, inner, TEXT);
            if !e.fresh {
                g.line(at(inner.right + 2.0, r.top + 5.0), at(inner.right + 2.0, r.bottom - 5.0), TEXT);
            }
            return;
        }
        if over {
            g.fill(r, 6.0, RAISED);
        }
        g.text(val, &g.mono, inner, c, align);
    }

    fn segments(&mut self, g: &Gfx, r: D2D_RECT_F, options: &[&str], selected: usize, act: impl Fn(usize) -> Act) {
        // the inner corners run parallel to the outer ones: inner radius = outer radius - padding
        const OUTER: f32 = 10.0;
        const PAD: f32 = 4.0;
        g.fill(r, OUTER, RAISED);
        let room = r.right - r.left - 2.0 * PAD;
        // "Never" needs more room than the numbers after it
        let first = if options == TIMES { 52.0 } else { room / options.len() as f32 };
        let rest = (room - first) / (options.len() - 1) as f32;
        for (i, o) in options.iter().enumerate() {
            let (x, w) = if i == 0 { (0.0, first) } else { (first + rest * (i - 1) as f32, rest) };
            let cell = rect(r.left + PAD + x, r.top + PAD, w, r.bottom - r.top - 2.0 * PAD);
            let over = self.hot(cell, act(i), Drag::Click);
            if i == selected {
                g.fill(cell, OUTER - PAD, PICKED);
            } else if over {
                g.fill(cell, OUTER - PAD, HOVER);
            }
            g.mid(o, &g.small, cell, if i == selected || over { TEXT } else { SECOND });
        }
    }

    // ---- header: navigation and the base station's screen ----

    fn header(&mut self, g: &Gfx) {
        for (i, (page, name)) in PAGES.into_iter().enumerate() {
            let r = rect(24.0 + i as f32 * 92.0, 20.0, 88.0, 36.0);
            let over = self.hot(r, Act::Page(page), Drag::Click);
            if self.page == page {
                g.fill(r, 8.0, RAISED);
            }
            g.mid(name, &g.title, r, if self.page == page || over { TEXT } else { MUTED });
        }
        let h = self.app.head;
        let r = rect(568.0, 16.0, 408.0, 44.0);
        g.fill(r, 8.0, 0);
        g.stroke(r, 8.0, LINE, 1.0);
        if !h.present {
            g.mid("BASE STATION NOT FOUND", &g.mono, r, SECOND);
            return;
        }
        let cells = |x: f32, n: u8| {
            for i in 0..8 {
                g.fill(rect(x + i as f32 * 7.0, 32.0, 5.0, 12.0), 1.0, if i < n { if n <= 1 { WARN } else { TEXT } } else { LINE });
            }
        };
        match h.percent() {
            Some(_) => {
                g.left("\u{E7F6}", &g.icon, rect(584.0, 16.0, 24.0, 44.0), TEXT);
                cells(608.0, h.battery);
                if h.power == Power::Charging {
                    g.left("\u{E945}", &g.icon, rect(664.0, 16.0, 18.0, 44.0), ACCENT);
                }
            }
            None => g.left("HEADSET OFF", &g.mono, rect(584.0, 16.0, 104.0, 44.0), SECOND),
        }
        g.left("SPARE", &g.mono, rect(684.0, 16.0, 44.0, 44.0), SECOND);
        cells(728.0, h.spare);
        // the wheel counts down from 0; its unit is not documented, so none is shown
        g.left(&format!("VOL {}", if h.volume == 0 { "MAX".into() } else { format!("\u{2212}{}", h.volume) }), &g.mono, rect(800.0, 16.0, 72.0, 44.0), TEXT);
        let r = rect(868.0, 24.0, 68.0, 28.0);
        if !self.app.rival {
            let over = self.hot(r, Act::Anc, Drag::Click);
            g.fill(r, 6.0, if over { HOVER } else { RAISED });
        }
        g.mid(["ANC OFF", "TRANSP", "ANC ON"][self.field(0).min(2) as usize], &g.mono, r, TEXT);
        g.mid(if h.mic_muted { "\u{F781}" } else { "\u{E720}" }, &g.icon, rect(940.0, 16.0, 28.0, 44.0), if h.mic_muted { WARN } else { TEXT });
    }

    /// What the plug-in is doing, and what its button offers.
    fn plugin(&self) -> (&'static str, Option<&'static str>) {
        let a = &self.app;
        match a.plugin {
            _ if a.installing => ("Windows asks for admin rights, and sound stops briefly", Some("Working\u{2026}")),
            _ if !a.headset_found() => ("Waiting for the headset's base station", None),
            Installed::No if !crate::setup::available() => ("This build comes without the plug-in, so the mixer and EQ do nothing", None),
            Installed::No if a.install_failed => ("It could not be installed, so the mixer and EQ do nothing", Some("Install plug-in")),
            Installed::No => ("Not installed, so the mixer and EQ do nothing. Windows asks for admin rights, and sound stops briefly", Some("Install plug-in")),
            Installed::Old => ("From another version of this app, so the mixer and EQ do nothing until it is updated", Some("Update plug-in")),
            Installed::Off => ("Audio enhancements are off for the headset in Windows, so the mixer and EQ do nothing", Some("Turn on")),
            Installed::Yes if a.running() => {
                ("Does the EQ and mixing inside Windows. Programs play straight to the headset, with no added delay", Some("Remove plug-in"))
            }
            Installed::Yes if a.rival => ("Paused while another headset program is running", Some("Remove plug-in")),
            Installed::Yes => ("Installed, but Windows has not started it, so the mixer and EQ do nothing. Trying again", Some("Remove plug-in")),
        }
    }

    /// What the microphone's equalizer is doing, and whether its switch works.
    fn mic_eq(&self) -> (&'static str, bool) {
        let a = &self.app;
        match a.plugin {
            _ if a.installing => ("Windows asks for admin rights, and sound stops briefly", false),
            _ if a.mic_id().is_none() => ("Waiting for the headset's microphone", false),
            _ if a.mic_failed => ("That did not work, so nothing has changed. Try again", a.mic_eq || a.plugin == Installed::Yes),
            _ if a.mic_eq && !a.running() => ("On, but the audio plug-in is not running, so your voice is unchanged", true),
            _ if a.mic_eq => ("Every program that uses the headset's microphone hears your voice with the EQ of the Mic tab", true),
            Installed::Yes => ("Shapes your voice for all programs. Windows asks for admin rights, and sound stops briefly", true),
            _ => ("Needs the audio plug-in, which is not working yet", false),
        }
    }

    /// Explains why sound or controls are not ours yet. Returns true if it drew.
    fn notice(&mut self, g: &Gfx, y: f32) -> bool {
        let (text, button) = if self.app.rival {
            ("Another headset program is running and controls the headset. Close it to use this app", Some(("Close it", Act::CloseRival)))
        } else if !self.app.headset_found() {
            ("Waiting for the headset's base station", None)
        } else if self.page == Page::Mixer && self.app.plugin != Installed::Yes {
            // Settings has its own row for this, and the headset page works without the plug-in
            let text = match self.app.plugin {
                Installed::Off => "Audio enhancements are off for the headset in Windows, so the mixer and EQ do nothing",
                Installed::Old => "The audio plug-in is from another version, so the mixer and EQ do nothing",
                _ => "The audio plug-in is not installed, so the mixer and EQ do nothing",
            };
            (text, self.plugin().1.map(|label| (label, Act::Plugin)))
        } else {
            return false;
        };
        g.fill(rect(24.0, y, 952.0, 48.0), 14.0, CARD);
        g.left(text, &g.body, rect(44.0, y, 760.0, 48.0), TEXT);
        if let Some((label, act)) = button {
            self.button(g, rect(820.0, y + 8.0, 140.0, 32.0), label, act, true);
        }
        true
    }

    // ---- pages ----

    fn mixer(&mut self, g: &Gfx) {
        const ICONS: [&str; 6] = ["\u{E9E9}", "\u{E7FC}", "\u{E8BD}", "\u{E8D6}", "\u{E71D}", "\u{E720}"];
        let carried = self.carry.as_ref().and_then(|c| Some((c.app.clone(), c.at?)));
        for (n, icon) in ICONS.iter().enumerate() {
            let slot = n.wrapping_sub(1); // 0..=3 are channels; the first strip is the master, the last the microphone
            let (master, mic) = (n == 0, n == 5);
            let card = strip(n);
            let x = card.left;
            g.fill(card, 14.0, CARD);
            if !master && !mic && carried.as_ref().is_some_and(|(_, (x, y))| channel_at(*x, *y) == Some(slot)) {
                g.stroke(card, 14.0, ACCENT, 2.0);
            }
            g.left(icon, &g.icon, rect(x + 16.0, 88.0, 24.0, 40.0), SECOND);
            g.left(
                if master {
                    "Master"
                } else if mic {
                    "Mic"
                } else {
                    NAMES[slot]
                },
                &g.title,
                rect(x + 44.0, 88.0, 100.0, 40.0),
                TEXT,
            );

            let (top, len) = (148.0, 196.0);
            let (act, mute, muted) = if master {
                (Act::Master, Act::MasterMute, self.app.master_muted)
            } else if mic {
                (Act::Mic, Act::MicMute, self.app.mic_muted)
            } else {
                (Act::Fader(slot), Act::Mute(slot), self.app.cfg.mute[slot])
            };
            let over = self.hot(rect(x + 44.0, top - 12.0, 64.0, len + 24.0), act, Drag::Up);
            let v = self.value(act).clamp(0.0, 1.0);
            for i in 0..=4 {
                let y = top + len * i as f32 / 4.0;
                g.line(at(x + 48.0, y), at(x + 56.0, y), LINE);
            }
            // the master is a ceiling: a channel's track ends where its fader has to stop
            let ceiling = if master || mic { 1.0 } else { self.app.cfg.master };
            g.fill(rect(x + 74.0, top + (1.0 - ceiling) * len, 4.0, ceiling * len), 2.0, LINE);
            let y = top + (1.0 - v) * len;
            // live level, on a 60 dB scale
            let peak = if master {
                self.app.peaks.iter().fold(0f32, |m, p| m.max(*p))
            } else if mic {
                self.app.mic_peak
            } else {
                self.app.peaks[slot]
            };
            let lit = ((20.0 * peak.max(1e-4).log10() + 60.0) / 60.0).clamp(0.0, 1.0) * len;
            g.fill(rect(x + 96.0, top, 4.0, len), 2.0, RAISED);
            if lit > 1.0 {
                g.fill(rect(x + 96.0, top + len - lit, 4.0, lit), 2.0, ACCENT);
            }
            let cap = rect(x + 62.0, y - 9.0, 28.0, 18.0);
            g.fill(cap, 5.0, if over { TEXT } else { 0xd2d2d6 });
            g.line(at(x + 68.0, y), at(x + 84.0, y), MUTED);

            let max = if ceiling < 1.0 && v >= ceiling { " max" } else { "" };
            let val = format!("{:.0}%{max}", v * 100.0);
            self.number(g, rect(x + 36.0, 356.0, 80.0, 24.0), act, &val, if muted { MUTED } else { TEXT }, DWRITE_TEXT_ALIGNMENT_CENTER);
            let r = rect(x + 56.0, 384.0, 40.0, 32.0);
            let over = self.hot(r, mute, Drag::Click);
            g.fill(r, 8.0, if over { HOVER } else { RAISED });
            let icon = match (mic, muted) {
                (true, true) => "\u{F781}",
                (true, false) => "\u{E720}",
                (false, true) => "\u{E74F}",
                (false, false) => "\u{E767}",
            };
            g.mid(icon, &g.icon, r, if muted { WARN } else { TEXT });
            g.line(at(x + 16.0, 432.0), at(x + 136.0, 432.0), LINE);
            if master {
                g.left("Volume keys", &g.small, rect(x + 16.0, 444.0, 120.0, 20.0), MUTED);
                g.left(if self.app.cfg.lock_volume { "Ignored" } else { "Move this fader" }, &g.small, rect(x + 16.0, 464.0, 128.0, 20.0), SECOND);
                let label = if self.app.cfg.lock_volume { "Locked at 100%" } else { "Lock at 100%" };
                self.button(g, rect(x + 16.0, 496.0, 120.0, 32.0), label, Act::Lock, self.app.cfg.lock_volume);
            } else if mic {
                g.left("Headset microphone", &g.small, rect(x + 16.0, 444.0, 128.0, 20.0), MUTED);
                if self.app.mic_blocked {
                    g.left("Blocked by Windows", &g.small, rect(x + 16.0, 464.0, 128.0, 20.0), WARN);
                }
            } else {
                let list: Vec<(usize, String)> = self.app.apps.iter().enumerate().filter(|a| a.1.channel == slot).map(|(i, a)| (i, a.name.clone())).collect();
                if list.is_empty() {
                    g.left("No programs", &g.small, rect(x + 16.0, 444.0, 120.0, 20.0), MUTED);
                }
                let shown = if list.len() > 3 { 2 } else { list.len() };
                let mut rows: Vec<(Act, String)> = list.iter().take(shown).map(|(i, name)| (Act::App(*i), name.clone())).collect();
                if list.len() > shown {
                    rows.push((Act::More(slot), format!("{} more", list.len() - shown)));
                }
                for (row, (act, name)) in rows.into_iter().enumerate() {
                    let r = rect(x + 8.0, 440.0 + row as f32 * 32.0, 136.0, 28.0);
                    if self.hot(r, act, Drag::Click) {
                        g.fill(r, 6.0, RAISED);
                    }
                    g.left(&name, &g.small, rect(x + 16.0, r.top, 96.0, 28.0), if carried.as_ref().is_some_and(|c| c.0 == name) { MUTED } else { TEXT });
                    g.right("\u{E712}", &g.icon, rect(x + 112.0, r.top, 24.0, 28.0), MUTED);
                }
            }
        }
        if !self.notice(g, 560.0) {
            self.chatmix(g);
        }
        if let Some((name, (x, y))) = carried {
            let r = rect(x - 60.0, y - 14.0, 120.0, 28.0);
            g.fill(r, 6.0, ACCENT);
            g.mid(&name, &g.small, r, ON_ACCENT);
        }
    }

    fn chatmix(&mut self, g: &Gfx) {
        g.fill(rect(24.0, 560.0, 952.0, 80.0), 14.0, CARD);
        g.left("ChatMix", &g.title, rect(44.0, 560.0, 100.0, 80.0), TEXT);
        g.right("Game", &g.body, rect(140.0, 560.0, 60.0, 80.0), SECOND);
        self.slider(g, 224.0, 600.0, 400.0, Act::ChatMix, 0.5);
        g.left("Chat", &g.body, rect(648.0, 560.0, 40.0, 80.0), SECOND);
        // positive is toward chat, as on the slider
        let mix = (self.app.cfg.chatmix * 100.0).round();
        let sign = if mix > 0.0 {
            "+"
        } else if mix < 0.0 {
            "\u{2212}"
        } else {
            ""
        };
        self.number(g, rect(688.0, 588.0, 64.0, 24.0), Act::ChatMix, &format!("{sign}{:.0}%", mix.abs()), TEXT, DWRITE_TEXT_ALIGNMENT_TRAILING);
        let line = if !self.app.running() {
            "Audio plug-in not running yet"
        } else if self.app.head.power == Power::Off {
            "Headset off, playing to line out"
        } else {
            "Playing to the headset"
        };
        g.right(line, &g.small, rect(764.0, 560.0, 192.0, 80.0), MUTED);
    }

    fn equalizer(&mut self, g: &Gfx) {
        self.segments(g, rect(24.0, 80.0, 440.0, 36.0), &EQS, self.channel, Act::Channel);
        if self.channel == MIC && !self.app.mic_eq {
            let (text, works) = self.mic_eq();
            g.fill(rect(24.0, 136.0, 952.0, 112.0), 14.0, CARD);
            g.left("Microphone EQ", &g.title, rect(44.0, 160.0, 700.0, 24.0), TEXT);
            g.left(text, &g.small, rect(44.0, 192.0, 720.0, 20.0), MUTED);
            if works {
                self.button(g, rect(816.0, 176.0, 140.0, 32.0), "Turn on", Act::MicEq, true);
            }
            return;
        }
        let e = self.app.cfg.eq[self.channel].clone();
        self.button(g, rect(576.0, 82.0, 96.0, 32.0), "Presets", Act::Presets, false);
        self.button(g, rect(680.0, 82.0, 72.0, 32.0), "Flat", Act::Flat, false);
        // that one is for the headphones
        if self.channel != MIC {
            let r = rect(760.0, 82.0, 120.0, 32.0);
            self.button(g, r, "Default tuning", Act::Tuned, false);
            // held down, it fills from the left, and the label turns dark where the fill has got to
            let full = self.hold();
            if full > 0.0 {
                let part = D2D_RECT_F { right: r.left + (r.right - r.left) * full, ..r };
                unsafe { g.rt.PushAxisAlignedClip(&part, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
                g.fill(r, 8.0, ACCENT);
                g.mid(if full < 1.0 { "Default tuning" } else { "Saved" }, &g.small, r, ON_ACCENT);
                unsafe { g.rt.PopAxisAlignedClip() };
            }
        }
        g.right("EQ", &g.small, rect(896.0, 86.0, 32.0, 24.0), SECOND);
        self.switch(g, 936.0, 86.0, Act::EqOn, e.on);

        g.fill(GRAPH, 14.0, CARD);
        // what the headset plays right now, behind everything
        let sound = &self.app.spectrum.columns;
        if sound.iter().any(|h| *h > 0.0) {
            let (step, tall) = ((GRAPH.right - GRAPH.left) / (sound.len() - 1) as f32, GRAPH.bottom - GRAPH.top);
            // a silent column's edge sinks out of the graph, under the frame
            let floor = GRAPH.bottom + 1.0;
            let tops: Vec<Vector2> = sound.iter().enumerate().map(|(i, h)| at(GRAPH.left + i as f32 * step, floor - h * (tall + 1.0))).collect();
            let _ = g.area(&tops, floor);
            // a frame in the window's colour rounds off the corners the shape has filled
            g.stroke(rect(GRAPH.left - 4.0, GRAPH.top - 4.0, GRAPH.right - GRAPH.left + 8.0, tall + 8.0), 18.0, BG, 8.0);
        }
        for d in [-12.0, -6.0, 0.0, 6.0, 12.0] {
            g.line(at(GRAPH.left, graph_y(d)), at(GRAPH.right, graph_y(d)), if d == 0.0 { PICKED } else { LINE });
            g.right(
                &format!(
                    "{}{:.0}",
                    if d > 0.0 {
                        "+"
                    } else if d < 0.0 {
                        "\u{2212}"
                    } else {
                        ""
                    },
                    d.abs()
                ),
                &g.mono,
                rect(16.0, graph_y(d) - 10.0, 38.0, 20.0),
                MUTED,
            );
        }
        for f in [50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10_000.0] {
            let x = graph_x(f);
            g.line(at(x, GRAPH.top), at(x, GRAPH.bottom), RAISED);
            g.mid(&if f >= 1000.0 { format!("{}k", f / 1000.0) } else { f.to_string() }, &g.mono, rect(x - 24.0, GRAPH.bottom + 2.0, 48.0, 20.0), MUTED);
        }
        self.hot(GRAPH, Act::Point(usize::MAX), Drag::Graph);
        let shape = |coefs: Vec<Coef>| {
            (0..=456).map(move |i| {
                let x = GRAPH.left + i as f32 * 2.0;
                let f = 20.0 * 1000f64.powf(i as f64 / 456.0);
                at(x, graph_y(total_db(&coefs, f) as f32))
            })
        };
        if e.on
            && self.chosen
            && let Some(b) = e.bands.get(self.point).filter(|b| b.on)
        {
            let _ = g.curve(shape(vec![b.coef()]), Some(MUTED), 1.0);
        }
        let all: Vec<Coef> = e.bands.iter().copied().chain(tone_bands(e.tone)).filter(|b| b.on).map(|b| b.coef()).collect();
        let _ = g.curve(shape(all), (!e.on).then_some(MUTED), 2.5);
        // hit areas in number order for Tab
        let over: [bool; 10] = std::array::from_fn(|i| {
            let (x, y) = dot_at(&e.bands[i]);
            self.hot(rect(x - 12.0, y - 12.0, 24.0, 24.0), Act::Point(i), Drag::Graph)
        });
        // what the mouse or keyboard is on, at the side of the graph away from it, or it would hide points; else under the buttons
        let on = [self.held.map(|h| h.act), self.hover, self.focus].into_iter().flatten().find_map(|a| match a {
            Act::Point(i) => e.bands.get(i).map(|b| (i, b)),
            _ => None,
        });
        let point = on.map(|(i, b)| {
            let gain = if b.kind.has_gain() { format!("{}   ", db(b.gain)) } else { String::new() };
            let keys = if self.focus == Some(Act::Point(i)) { "Arrows move it, Enter for more" } else { "Wheel: Q   Double-click: 0 dB" };
            format!("{}   {}   {gain}Q {:.2}      {keys}", i + 1, hz(b.freq), b.q)
        });
        let tuned = [self.hover, self.focus].contains(&Some(Act::Tuned));
        let about = tuned.then(|| "Click to load it, hold to save this EQ as the default".to_string()).or(point);
        if let Some(s) = self.note.map(|n| n.0.to_string()).or(about) {
            let left = on.is_some_and(|(_, b)| dot_at(b).0 > (GRAPH.left + GRAPH.right) / 2.0);
            let r = rect(if left { GRAPH.left + 8.0 } else { GRAPH.right - 408.0 }, GRAPH.top + 8.0, 400.0, 28.0);
            g.fill(r, 8.0, RAISED);
            g.mid(&s, &g.small, r, TEXT);
        }
        // drawn with the selected point last, so no other covers it
        for i in (0..10).filter(|i| *i != self.point).chain([self.point]) {
            let b = e.bands[i];
            let (x, y) = dot_at(&b);
            let me = self.chosen && i == self.point;
            let (r, c) = (if me || over[i] { 11.0 } else { 9.0 }, hue(b.freq));
            if me {
                g.dot(x, y, r + 3.5, TEXT);
            }
            // a dark rim parts the dot from the curve, which has its colour
            g.dot(x, y, r + 1.5, CARD);
            g.dot(x, y, r, c);
            // a point that is off is only a ring, so its strike shows on any colour
            if !b.on {
                g.dot(x, y, r - 1.5, CARD);
            }
            g.mid(&(i + 1).to_string(), &g.small, rect(x - 12.0, y - 11.0, 24.0, 20.0), if b.on { ON_ACCENT } else { c });
            if !b.on {
                g.line(at(x - 9.0, y + 9.0), at(x + 9.0, y - 9.0), WARN);
            }
        }

        // the whole channel
        g.fill(rect(24.0, 480.0, 952.0, 72.0), 14.0, CARD);
        let level = if e.level == 0.0 { "Off".into() } else { format!("{:.0}%", e.level * 100.0) };
        for (i, (act, name, val, from)) in [
            (Act::Tone(0), "Bass", db(e.tone[0]), 0.5),
            (Act::Tone(1), "Voice", db(e.tone[1]), 0.5),
            (Act::Tone(2), "Treble", db(e.tone[2]), 0.5),
            (Act::Boost, "Preamp", db(e.boost), 0.5),
            (Act::Level, "Smart volume", level, 0.0),
        ]
        .into_iter()
        .enumerate()
        {
            self.labelled(g, 44.0 + i as f32 * 188.0, 484.0, 160.0, act, name, &val, from);
        }
        // the selected point, at the bottom so that nothing moves when it comes and goes
        if !self.chosen {
            return;
        }
        let b = e.bands[self.point];
        g.fill(rect(24.0, 568.0, 952.0, 72.0), 14.0, CARD);
        g.left(&format!("Point {}", self.point + 1), &g.title, rect(44.0, 568.0, 72.0, 72.0), TEXT);
        self.switch(g, 116.0, 592.0, Act::PointOn, b.on);
        self.button(g, rect(172.0, 588.0, 96.0, 32.0), kind_name(b.kind), Act::PointKind, false);
        let gain = if b.kind.has_gain() { db(b.gain) } else { "\u{2013}".into() };
        for (i, (act, name, val, from)) in
            [(Act::Freq, "Frequency", hz(b.freq), 0.0), (Act::Gain, "Gain", gain, 0.5), (Act::Q, "Q", format!("{:.2}", b.q), 0.0)].into_iter().enumerate()
        {
            self.labelled(g, 300.0 + i as f32 * 228.0, 572.0, 200.0, act, name, &val, from);
        }
    }

    #[allow(clippy::too_many_arguments)] // one call per slider row, each value different
    fn labelled(&mut self, g: &Gfx, x: f32, y: f32, w: f32, act: Act, name: &str, val: &str, from: f32) {
        g.left(name, &g.small, rect(x, y + 8.0, w, 20.0), SECOND);
        self.slider(g, x, y + 44.0, w, act, from);
        if act == Act::Gain && !self.app.cfg.eq[self.channel].bands[self.point].kind.has_gain() {
            g.right(val, &g.mono, rect(x, y + 6.0, w, 24.0), MUTED);
        } else {
            self.number(g, rect(x + w - 80.0, y + 6.0, 88.0, 24.0), act, val, TEXT, DWRITE_TEXT_ALIGNMENT_TRAILING);
        }
    }

    fn field(&self, i: usize) -> u8 {
        let real = (FIELDS[i].get)(&self.app.head);
        // anything new from the device wins, for example its own button
        self.picked[i].filter(|p| p.1.elapsed() < HOLD && p.2 == real).map_or(real, |p| p.0)
    }

    /// True when a note or a pick runs out: one the device ignored must leave the screen without waiting for the mouse.
    pub fn expired(&mut self) -> bool {
        let mut any = self.note.take_if(|n| n.1.elapsed() >= HOLD * 2).is_some();
        for p in &mut self.picked {
            any |= p.take_if(|p| p.1.elapsed() >= HOLD).is_some();
        }
        any
    }

    fn headset(&mut self, g: &Gfx) {
        let noticed = self.notice(g, 592.0);
        // the settings go over USB, so they work without the plug-in or the headset's sound device
        let live = self.app.head.present && !self.app.rival;
        for (i, f) in FIELDS.iter().enumerate() {
            let (x, row) = (24.0 + (i / 7) as f32 * 484.0, (i % 7) as f32);
            if row == 0.0 {
                g.fill(rect(x, 80.0, 468.0, 496.0), 14.0, CARD);
                g.left(f.group, &g.title, rect(x + 20.0, 88.0, 200.0, 40.0), TEXT);
            }
            let y = 136.0 + row * 64.0;
            let v = self.field(i);
            g.left(f.label, &g.body, rect(x + 20.0, y, 160.0, 36.0), if live { SECOND } else { MUTED });
            if !live {
                g.right("\u{2013}", &g.mono, rect(x + 180.0, y, 268.0, 36.0), MUTED);
                continue;
            }
            if f.options.is_empty() {
                self.slider(g, x + 180.0, y + 18.0, 224.0, Act::FieldSlide(i), 0.0);
                self.number(g, rect(x + 412.0, y + 6.0, 44.0, 24.0), Act::FieldSlide(i), &v.to_string(), TEXT, DWRITE_TEXT_ALIGNMENT_TRAILING);
            } else {
                self.segments(g, rect(x + 180.0, y, 268.0, 36.0), f.options, v as usize, |n| Act::Field(i, n as u8));
            }
        }
        if live && !noticed {
            g.left("Changes apply at once and are saved on the headset", &g.small, rect(24.0, 592.0, 600.0, 32.0), MUTED);
        }
    }

    fn settings(&mut self, g: &Gfx) {
        let (state, button) = self.plugin();
        let (mic, mic_works) = self.mic_eq();
        let update = match &self.app.update {
            Update::Current => "Looks on GitHub once a day. A new version replaces this one and runs from the next start on".into(),
            Update::Ready(v) => format!("Version {v} is in place and runs from the next start on"),
            Update::Failed => "The last try did not work. Trying again within the hour".into(),
            Update::Stuck(v) => format!("Version {v} is out, but this folder does not allow changes. Download it from GitHub, or move the app"),
        };
        let rows = [
            (Act::Plugin, "Audio plug-in", state, false),
            (Act::MicEq, "Microphone EQ", mic, self.app.mic_eq),
            (Act::Autostart, "Start with Windows", "Opens in the tray when you sign in", self.app.autostart),
            (
                Act::Lock,
                "Lock volume at 100%",
                "Sets the master and all channels to 100%. Volume keys and other programs cannot change it, but the channel faders still work",
                self.app.cfg.lock_volume,
            ),
            (
                Act::FlatWhenOff,
                "Skip the EQ while the headset is off",
                "For speakers on the base station's line out, which need no headphone tuning",
                self.app.cfg.flat_when_off,
            ),
            (Act::ReplaceRival, "Close other headset software at startup", "Such software would overwrite the headset's settings", self.app.cfg.close_rival),
            (Act::AutoUpdate, "Update automatically", &update, self.app.cfg.auto_update),
        ];
        g.fill(rect(24.0, 80.0, 952.0, 476.0), 14.0, CARD);
        for (i, (act, title, help, on)) in rows.into_iter().enumerate() {
            let y = 80.0 + i as f32 * 68.0;
            g.left(title, &g.title, rect(44.0, y + 10.0, 700.0, 24.0), TEXT);
            g.left(help, &g.small, rect(44.0, y + 36.0, 800.0, 20.0), MUTED);
            if act != Act::Plugin && (act != Act::MicEq || mic_works) {
                self.switch(g, 916.0, y + 22.0, act, on);
            } else if let Some(label) = button.filter(|_| act == Act::Plugin) {
                self.button(g, rect(816.0, y + 18.0, 140.0, 32.0), label, act, false);
            }
            if act == Act::AutoUpdate && matches!(self.app.update, Update::Ready(_)) {
                self.button(g, rect(760.0, y + 18.0, 140.0, 32.0), "Restart now", Act::Restart, false);
            }
            if i > 0 {
                g.line(at(44.0, y), at(956.0, y), LINE);
            }
        }
        g.left(&format!("Arct*Mix {}", env!("CARGO_PKG_VERSION")), &g.small, rect(24.0, 562.0, 100.0, 20.0), MUTED);
        self.notice(g, 592.0);
    }

    // ---- values ----

    /// Slider position 0..1.
    fn value(&self, act: Act) -> f32 {
        let e = &self.app.cfg.eq[self.channel];
        let b = &e.bands[self.point];
        let sym = |v: f32| (v + 12.0) / 24.0;
        match act {
            Act::Fader(c) => self.app.cfg.volume[c],
            Act::Master => self.app.cfg.master,
            Act::Mic => self.app.mic_volume,
            Act::ChatMix => (self.app.cfg.chatmix + 1.0) / 2.0,
            Act::Freq => log_pos(b.freq, 20.0, 20_000.0),
            Act::Gain if !b.kind.has_gain() => 0.5,
            Act::Gain => sym(b.gain),
            Act::Q => log_pos(b.q, Q_MIN, 10.0),
            Act::Tone(i) => sym(e.tone[i]),
            Act::Boost => sym(e.boost),
            Act::Level => e.level,
            Act::FieldSlide(i) => (self.field(i).max(1) - 1) as f32 / 9.0,
            _ => 0.0,
        }
    }

    /// Takes a slider position 0..1.
    fn set_value(&mut self, act: Act, p: f32) {
        let p = p.clamp(0.0, 1.0);
        // plus/minus sliders catch at zero
        let catch = |v: f32, near: f32| if v.abs() < near { 0.0 } else { v };
        self.put(
            act,
            match act {
                Act::ChatMix => catch(p * 200.0 - 100.0, 3.0),
                Act::Freq => log_val(p, 20.0, 20_000.0),
                Act::Gain | Act::Tone(_) | Act::Boost => catch(p * 24.0 - 12.0, 0.25),
                Act::Q => log_val(p, Q_MIN, 10.0),
                Act::FieldSlide(_) => p * 9.0 + 1.0,
                _ => p * 100.0,
            },
        );
    }

    /// Takes a number in the unit on screen: percent, Hz, dB, Q or a step.
    fn put(&mut self, act: Act, v: f32) {
        let part = (v.round() / 100.0).clamp(0.0, 1.0);
        let gain = round_to(v.clamp(-12.0, 12.0), 0.1);
        let (ch, pt) = (self.channel, self.point);
        let e = &mut self.app.cfg.eq[ch];
        match act {
            Act::Fader(c) => return self.app.set_volume(c, part),
            Act::Mic => return self.app.set_mic_volume(part),
            Act::Master if self.app.cfg.lock_volume => return,
            Act::Master => return self.app.set_master(part),
            Act::ChatMix => return self.app.set_chatmix((v.round() / 100.0).clamp(-1.0, 1.0)),
            Act::Freq => e.bands[pt].freq = v.clamp(20.0, 20_000.0).round(),
            Act::Gain if !e.bands[pt].kind.has_gain() => return,
            Act::Gain => e.bands[pt].gain = gain,
            Act::Q => e.bands[pt].q = round_to(v.clamp(Q_MIN, 10.0), 0.01),
            Act::Tone(i) => e.tone[i] = gain,
            Act::Boost => e.boost = gain,
            Act::Level => e.level = part,
            Act::FieldSlide(i) => return self.pick(i, v.round().clamp(1.0, 10.0) as u8),
            _ => return,
        }
        self.app.apply();
    }

    /// The number to start typing from, in the unit `put` takes.
    fn plain(&self, act: Act) -> String {
        let e = &self.app.cfg.eq[self.channel];
        let b = &e.bands[self.point];
        match act {
            Act::ChatMix => format!("{:.0}", self.app.cfg.chatmix * 100.0),
            Act::Freq => format!("{:.0}", b.freq),
            Act::Gain => format!("{:.1}", b.gain),
            Act::Q => format!("{:.2}", b.q),
            Act::Tone(i) => format!("{:.1}", e.tone[i]),
            Act::Boost => format!("{:.1}", e.boost),
            Act::FieldSlide(i) => self.field(i).to_string(),
            _ => format!("{:.0}", self.value(act) * 100.0),
        }
    }

    // ---- typing a number ----

    fn edit(&mut self, act: Act) {
        let fixed = match act {
            Act::Gain => !self.app.cfg.eq[self.channel].bands[self.point].kind.has_gain(),
            Act::Master => self.app.cfg.lock_volume,
            _ => false,
        };
        if !fixed {
            self.edit = Some(Edit { act, text: self.plain(act), fresh: true });
        }
    }
    /// Takes over what was typed. Something that is no number changes nothing.
    pub fn finish(&mut self) {
        let Some(e) = self.edit.take().filter(|e| !e.fresh) else { return };
        if let Some(v) = parse(e.act, &e.text) {
            let from = self.snap();
            self.put(e.act, v);
            self.record(from, None);
        }
    }
    /// A character from the keyboard. On a focused slider, a number starts typing.
    pub fn typed(&mut self, c: char) {
        const BACKSPACE: char = '\u{8}';
        if self.edit.is_none()
            && (c.is_ascii_digit() || "+-.,".contains(c))
            && let Some(h) = self.hots.iter().find(|h| Some(h.act) == self.focus && matches!(h.drag, Drag::Across | Drag::Up))
        {
            self.edit(h.act);
        }
        let Some(e) = &mut self.edit else { return };
        // as much as its box can show
        let room = match e.act {
            Act::FieldSlide(_) => 3,
            Act::ChatMix => 6,
            _ => 8,
        };
        if c != BACKSPACE && c.is_control() {
            return;
        }
        if std::mem::take(&mut e.fresh) {
            e.text.clear();
        }
        if c == BACKSPACE {
            e.text.pop();
        } else if e.text.chars().count() < room {
            e.text.push(c);
        }
    }

    // ---- undo ----

    fn snap(&self) -> Snap {
        Snap { cfg: self.app.cfg.clone(), mic: self.app.mic_volume, fields: std::array::from_fn(|i| self.field(i)) }
    }
    /// Remembers what changed since `from`. Quick steps on one control, as from the wheel, count as one.
    fn record(&mut self, from: Snap, act: Option<Act>) {
        let to = self.snap();
        if from == to {
            return;
        }
        self.redo.clear();
        let view = (self.page, self.channel, self.point);
        if let Some(last) = self.undo.last_mut()
            && act.is_some()
            && last.act == act
            && last.view == view
            && last.at.elapsed() < Duration::from_secs(1)
            && last.to == from
        {
            (last.to, last.at) = (to, Instant::now());
            if last.from == last.to {
                self.undo.pop();
            }
            return;
        }
        if self.undo.len() == 100 {
            self.undo.remove(0);
        }
        self.undo.push(Step { from, to, view, act, at: Instant::now() });
    }
    /// Takes back the last change, or repeats the last one taken back, and shows where it happened.
    pub fn undo(&mut self, again: bool) {
        if self.edit.take().is_some() || self.before.is_some() {
            return; // only drops what was being typed; and never pulls a value from under the mouse
        }
        let Some(s) = (if again { self.redo.pop() } else { self.undo.pop() }) else { return };
        let (from, to) = if again { (&s.from, &s.to) } else { (&s.to, &s.from) };
        self.app.redo(&from.cfg, &to.cfg);
        // Windows rounds the microphone's volume a little
        if from.mic != to.mic && (self.app.mic_volume - from.mic).abs() < 0.01 {
            self.app.set_mic_volume(to.mic);
        }
        for i in (0..FIELDS.len()).filter(|i| from.fields[*i] != to.fields[*i]) {
            if self.field(i) == from.fields[i] {
                self.pick(i, to.fields[i]);
            }
        }
        (self.page, self.channel, self.point) = s.view;
        self.focus = None;
        self.note = None; // it may tell of what was just taken back
        if again { &mut self.undo } else { &mut self.redo }.push(Step { act: None, ..s });
    }
    /// A change that does not come from the window. In the middle of a drag it must not become part of the drag's step.
    pub fn outside(&mut self, f: impl FnOnce(&mut App)) {
        let old = self.app.cfg.clone();
        f(&mut self.app);
        if let Some(b) = &mut self.before {
            b.cfg.redo(&old, &self.app.cfg);
        }
    }
    pub fn send_app(&mut self, name: &str, channel: usize) {
        if self.app.cfg.route(name) == channel {
            return;
        }
        let from = self.snap();
        self.app.send_app(name, channel);
        self.record(from, None);
    }

    // ---- the channel's EQ as text ----

    pub fn eq(&self) -> &Eq {
        &self.app.cfg.eq[self.channel]
    }
    pub fn tell(&mut self, note: &'static str) {
        self.note = Some((note, Instant::now()));
    }
    /// Replaces the channel's EQ. Smart volume is not part of a curve and stays.
    pub fn load(&mut self, text: &str) {
        if self.edit.is_some() || self.before.is_some() {
            return; // never under a drag or a number being typed
        }
        match preset::parse(text) {
            Ok(eq) => {
                let from = self.snap();
                let e = &mut self.app.cfg.eq[self.channel];
                *e = Eq { level: e.level, ..eq };
                self.app.apply();
                self.record(from, None);
                self.note = None;
            }
            Err(why) => self.tell(why),
        }
    }

    /// Makes the channel's EQ what "Default tuning" loads, or brings the app's own tuning back.
    pub fn set_default(&mut self, own: bool) {
        let from = self.snap();
        self.app.cfg.tuned[self.channel] = own.then(|| Eq { on: true, level: 0.0, ..self.eq().clone() });
        self.record(from, None);
        self.tell(if own { "Saved as this channel's default tuning" } else { "Default tuning is the app's own again" });
    }
    /// How far "Default tuning" has been held towards saving, 0..1. A normal click is over before it starts.
    fn hold(&self) -> f32 {
        let on = self.held.is_some_and(|h| h.act == Act::Tuned) && self.hover == Some(Act::Tuned);
        let ms = |d: Duration| d.as_secs_f32() * 1000.0;
        if on { ((ms(self.pressed.elapsed()) - 150.0) / (ms(LONG) - 150.0)).clamp(0.0, 1.0) } else { 0.0 }
    }
    /// Saves the default once its button is full. True while the button has to be redrawn.
    pub fn holding(&mut self) -> bool {
        let full = self.hold();
        // without `before` this press has saved already, and letting go does nothing more
        if full >= 1.0 && self.before.take().is_some() {
            self.set_default(true);
        }
        full > 0.0
    }

    fn pick(&mut self, i: usize, v: u8) {
        if self.app.rival || self.field(i) == v {
            return;
        }
        self.picked[i] = Some((v, Instant::now(), (FIELDS[i].get)(&self.app.head)));
        if let Some(h) = &self.app.headset {
            h.set((FIELDS[i].set)(v));
        }
    }

    fn click(&mut self, act: Act) -> After {
        let ch = self.channel;
        let pt = self.point;
        let e = &mut self.app.cfg.eq[ch];
        match act {
            Act::Page(p) => {
                self.page = p;
                return After::Nothing;
            }
            Act::Channel(c) => {
                self.channel = c;
                return After::Nothing;
            }
            Act::Mute(c) => {
                self.app.toggle_mute(c);
                return After::Nothing;
            }
            Act::MasterMute => {
                self.app.toggle_master_mute();
                return After::Nothing;
            }
            Act::MicMute => {
                self.app.toggle_mic();
                return After::Nothing;
            }
            Act::FlatWhenOff => {
                self.app.cfg.flat_when_off ^= true;
                self.app.apply();
                return After::Nothing;
            }
            Act::App(i) => return After::AppMenu(i),
            Act::More(c) => return After::MoreMenu(c),
            Act::Presets => return After::Presets,
            Act::Plugin if self.app.plugin == Installed::Off => {
                self.app.allow_effects();
                return After::Nothing;
            }
            Act::Plugin => return After::Plugin,
            Act::Lock => {
                self.app.toggle_lock();
                return After::Nothing;
            }
            Act::Field(i, v) => {
                self.pick(i, v);
                return After::Nothing;
            }
            Act::Anc => {
                self.pick(0, (self.field(0) + 1) % 3);
                return After::Nothing;
            }
            Act::CloseRival => {
                self.app.close_rival();
                return After::Nothing;
            }
            Act::ReplaceRival => {
                self.app.cfg.close_rival ^= true;
                return After::Nothing;
            }
            Act::Autostart => {
                let on = !self.app.autostart;
                self.app.set_autostart(on);
                return After::Nothing;
            }
            Act::AutoUpdate => {
                self.app.toggle_updates();
                return After::Nothing;
            }
            Act::MicEq => return After::MicEq,
            Act::Restart => return After::Restart,
            Act::EqOn => e.on ^= true,
            Act::PointOn => e.bands[pt].on ^= true,
            Act::PointKind => {
                let k = [Kind::Peak, Kind::LowShelf, Kind::HighShelf, Kind::LowPass, Kind::HighPass, Kind::Notch];
                let i = k.iter().position(|x| *x == e.bands[pt].kind).unwrap_or(0);
                e.bands[pt].kind = k[(i + 1) % k.len()];
            }
            // a preamp below zero belongs to the curve it came with
            Act::Flat => *e = Eq { boost: e.boost.max(0.0), level: e.level, ..Eq::flat() },
            Act::Tuned => {
                *e = match &self.app.cfg.tuned[ch] {
                    Some(own) => Eq { level: e.level, ..own.clone() },
                    None => Eq { boost: e.boost.max(0.0), level: e.level, ..Eq::factory(ch) },
                }
            }
            _ => return After::Nothing,
        }
        self.app.apply();
        After::Nothing
    }

    // ---- input ----

    fn find(&self, x: f32, y: f32) -> Option<Hot> {
        let under = || self.hots.iter().rev().filter(|h| inside(&h.r, x, y));
        // the selected point is drawn on top, so it is the one the mouse takes
        under().find(|h| h.act == Act::Point(self.point)).or_else(|| under().next()).copied()
    }

    fn drag_to(&mut self, h: Hot, x: f32, y: f32) {
        match h.drag {
            Drag::Click | Drag::Type => {}
            Drag::Across => self.set_value(h.act, (x - self.grab.0 - h.r.left - 8.0) / (h.r.right - h.r.left - 16.0)),
            Drag::Up => self.set_value(h.act, 1.0 - (y - self.grab.1 - h.r.top - 12.0) / (h.r.bottom - h.r.top - 24.0)),
            Drag::Graph => {
                let (x, y) = (x - self.grab.0, y - self.grab.1);
                self.set_value(Act::Freq, (x - GRAPH.left) / (GRAPH.right - GRAPH.left));
                let gain = (0.5 - (y - GRAPH.top) / (GRAPH.bottom - GRAPH.top)) * 2.0 * SPAN;
                self.set_value(Act::Gain, (gain + 12.0) / 24.0);
            }
        }
    }

    pub fn down(&mut self, x: f32, y: f32) -> After {
        let hit = self.find(x, y);
        if hit.is_some_and(|h| h.drag == Drag::Type && self.edit.as_ref().is_some_and(|e| e.act == h.act)) {
            return After::Nothing; // a click into the number being typed
        }
        self.finish();
        self.focus = None;
        let Some(h) = hit else { return After::Nothing };
        if h.drag == Drag::Type {
            self.edit(h.act);
            return After::Nothing;
        }
        self.before = Some(self.snap());
        if let Act::Point(i) = h.act {
            if i == usize::MAX {
                (self.before, self.chosen) = (None, false);
                return After::Nothing;
            } // empty graph area
            self.chosen = true;
            self.point = i; // the point moves only once the mouse does
            let (px, py) = dot_at(&self.app.cfg.eq[self.channel].bands[i]);
            self.grab = (x - px, y - py);
        } else if h.drag != Drag::Click {
            // a press on the knob only takes hold of it: a jump there could pull every channel down with the master
            let p = self.value(h.act).clamp(0.0, 1.0);
            let off = match h.drag {
                Drag::Up => y - (h.r.bottom - 12.0 - p * (h.r.bottom - h.r.top - 24.0)),
                _ => x - (h.r.left + 8.0 + p * (h.r.right - h.r.left - 16.0)),
            };
            let on_knob = off.abs() <= 9.0;
            self.grab = if on_knob { (off, off) } else { (0.0, 0.0) };
            if !on_knob {
                self.drag_to(h, x, y);
            }
        }
        if let Act::App(i) = h.act {
            self.carry = self.app.apps.get(i).map(|a| Carry { app: a.name.clone(), from: (x, y), at: None });
        }
        (self.held, self.hover, self.pressed) = (Some(h), Some(h.act), Instant::now());
        After::Nothing
    }
    /// Returns true when the window should repaint.
    pub fn moved(&mut self, x: f32, y: f32) -> bool {
        if let Some(h) = self.held
            && h.drag != Drag::Click
        {
            self.drag_to(h, x, y);
            return true;
        }
        if let Some(c) = &mut self.carry
            && (c.at.is_some() || (x - c.from.0).hypot(y - c.from.1) > 5.0)
        {
            c.at = Some((x, y));
            return true;
        }
        let over = self.find(x, y).map(|h| h.act);
        std::mem::replace(&mut self.hover, over) != over
    }
    pub fn up(&mut self, x: f32, y: f32) -> After {
        self.holding(); // it may have filled up since the last redraw
        let r = self.release(x, y);
        self.cancel();
        r
    }
    fn release(&mut self, x: f32, y: f32) -> After {
        let held = self.held.take();
        let carry = self.carry.take();
        if let Some(Carry { app, at: Some(_), .. }) = carry {
            if let Some(c) = channel_at(x, y).filter(|c| *c != self.app.cfg.route(&app)) {
                self.app.send_app(&app, c);
            }
            return After::Nothing;
        }
        match held {
            Some(Hot { r, act: Act::App(_), .. }) if inside(&r, x, y) => {
                carry.and_then(|c| self.app.apps.iter().position(|a| a.name == c.app)).map_or(After::Nothing, After::AppMenu)
            }
            Some(Hot { act: Act::Tuned, .. }) if self.before.is_none() => After::Nothing, // held until it saved
            Some(h) if h.drag == Drag::Click && inside(&h.r, x, y) => self.click(h.act),
            _ => After::Nothing,
        }
    }
    /// The mouse was taken away mid-press, or Escape was pressed: nothing is dropped.
    pub fn cancel(&mut self) {
        (self.held, self.carry) = (None, None);
        if let Some(from) = self.before.take() {
            self.record(from, None); // where a drag has got to stays
        }
    }
    pub fn leave(&mut self) {
        self.hover = None;
    }
    /// Double-click puts a control back to its neutral value.
    pub fn reset_at(&mut self, x: f32, y: f32) {
        let act = self.find(x, y).filter(|h| h.drag != Drag::Type).map(|h| h.act);
        self.finish();
        let from = self.snap();
        match act {
            Some(a @ (Act::ChatMix | Act::Gain | Act::Tone(_) | Act::Boost)) => self.set_value(a, 0.5),
            Some(a @ Act::Level) => self.set_value(a, 0.0),
            Some(Act::Point(i)) if i != usize::MAX => {
                self.point = i;
                self.set_value(Act::Gain, 0.5)
            }
            _ => {
                self.down(x, y);
                return;
            }
        }
        self.record(from, None);
    }
    pub fn wheel(&mut self, x: f32, y: f32, clicks: f32) {
        // touchpads send fractions of a notch, too small to survive the rounding of the values
        self.roll += clicks;
        let clicks = self.roll.trunc();
        self.roll -= clicks;
        if clicks == 0.0 {
            return;
        }
        self.finish();
        let (from, h) = (self.snap(), self.held.or_else(|| self.find(x, y))); // a drag keeps its control
        match h {
            Some(Hot { act: Act::Point(i), .. }) if i != usize::MAX => {
                self.point = i;
                let q = self.value(Act::Q);
                self.set_value(Act::Q, q + clicks * 0.04)
            }
            Some(h) if matches!(h.drag, Drag::Across | Drag::Up | Drag::Type) => {
                let step = if matches!(h.act, Act::FieldSlide(_)) { 1.0 / 9.0 } else { 0.02 };
                let v = self.value(h.act);
                self.set_value(h.act, v + clicks * step)
            }
            _ => {}
        }
        if self.before.is_none() {
            self.record(from, h.map(|h| h.act)); // or it belongs to the drag it happened in
        }
    }
    /// The control the keyboard is on; none once the mouse has been used.
    pub fn focused(&self) -> Option<D2D_RECT_F> {
        self.hots.iter().find(|h| Some(h.act) == self.focus).map(|h| h.r)
    }
    /// Tab moves, Space or Enter presses, arrows change the focused control, and Enter or a digit types its number.
    pub fn key(&mut self, key: u16, shift: bool) -> After {
        if let Some(e) = &mut self.edit {
            match key {
                0x1b => self.edit = None,
                0x2e => (e.text, e.fresh) = (String::new(), false),
                0x0d => self.finish(),
                0x09 => {
                    self.focus = Some(e.act);
                    self.finish();
                    return self.press(key, shift);
                }
                _ => {}
            }
            return After::Nothing;
        }
        let from = self.snap();
        let r = self.press(key, shift);
        if self.before.is_none() {
            self.record(from, self.focus.filter(|_| (0x25..=0x28).contains(&key)));
        }
        r
    }
    fn press(&mut self, key: u16, shift: bool) -> After {
        const TAB: u16 = 9;
        if key == 0x1b {
            if self.held.is_none()
                && std::mem::take(&mut self.chosen)
                && matches!(self.focus, Some(Act::PointOn | Act::PointKind | Act::Freq | Act::Gain | Act::Q))
            {
                self.focus = Some(Act::Point(self.point)); // its panel is gone
            }
            self.cancel();
            return After::Nothing;
        }
        let stops: Vec<Hot> = self.hots.iter().filter(|h| h.act != Act::Point(usize::MAX) && h.drag != Drag::Type).copied().collect();
        if stops.is_empty() {
            return After::Nothing;
        }
        let now = self.focus.and_then(|f| stops.iter().position(|h| h.act == f));
        if key == TAB {
            if self.held.is_some() {
                return After::Nothing; // or the drag would go on with another point
            }
            if shift && self.focus == Some(Act::PointOn) {
                self.focus = Some(Act::Point(self.point)); // not the last point, which would then be selected
                return After::Nothing;
            }
            let n = stops.len();
            let next = match (now, shift) {
                (None, false) => 0,
                (None, true) => n - 1,
                (Some(i), false) => (i + 1) % n,
                (Some(i), true) => (i + n - 1) % n,
            };
            self.focus = Some(stops[next].act);
            if let Act::Point(i) = stops[next].act {
                self.point = i;
            }
            return After::Nothing;
        }
        let Some(h) = now.map(|i| stops[i]) else { return After::Nothing };
        if let Act::Point(i) = h.act {
            self.point = i; // the wheel may have picked another one since
        }
        let step = if matches!(h.act, Act::FieldSlide(_)) { 1.0 / 9.0 } else { 0.02 };
        let (dx, dy) = match key {
            0x25 => (-1.0, 0.0),
            0x27 => (1.0, 0.0),
            0x26 => (0.0, 1.0),
            0x28 => (0.0, -1.0),
            0x20 | 0x0d if h.drag == Drag::Click => return self.click(h.act),
            // Tab would walk on through the other points and select them
            0x20 | 0x0d if h.drag == Drag::Graph => {
                (self.focus, self.chosen) = (Some(Act::PointOn), true);
                return After::Nothing;
            }
            0x0d => {
                self.edit(h.act);
                return After::Nothing;
            }
            _ => return After::Nothing,
        };
        if h.drag == Drag::Graph {
            let (f, gain) = (self.value(Act::Freq), self.value(Act::Gain));
            if dx != 0.0 {
                self.set_value(Act::Freq, f + dx * 0.01);
            } else {
                self.set_value(Act::Gain, gain + dy * 0.5 / 24.0);
            }
        } else if h.drag != Drag::Click {
            let v = self.value(h.act);
            self.set_value(h.act, v + (dx + dy) * step);
        }
        After::Nothing
    }
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Peak => "Peak",
        Kind::LowShelf => "Low shelf",
        Kind::HighShelf => "High shelf",
        Kind::LowPass => "Low pass",
        Kind::HighPass => "High pass",
        Kind::Notch => "Notch",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Row;
    use windows::Win32::Graphics::Gdi::*;

    fn demo() -> Ui {
        let mut app = App::demo();
        app.head = State {
            present: true,
            power: Power::On,
            battery: 7,
            spare: 8,
            anc: 2,
            transparency: 4,
            auto_off: 6,
            mic_led: 10,
            radio: 1,
            volume: 10,
            gain: 2,
            mic_volume: 10,
            output: 1,
            chatmix: [100, 100],
            oled_dim: 1,
            oled_brightness: 5,
            ..Default::default()
        };
        app.cfg.volume = [0.85, 1.0, 0.7, 1.0];
        app.peaks = [0.32, 0.06, 0.2, 0.0];
        app.mic_peak = 0.1;
        // music, roughly: strong bass, less and less treble, and notes on top
        app.spectrum.columns = std::array::from_fn(|i| {
            let x = i as f32;
            (0.62 - x * 0.0042 + 0.07 * (x * 0.55).sin() + 0.05 * (x * 1.3).sin()) * (x / 8.0).min(1.0) * ((96.0 - x) / 14.0).min(1.0)
        });
        app.apps = [("eldenring", 0), ("Discord", 1), ("Spotify", 2), ("brave", 2), ("vlc", 2), ("firefox", 2)]
            .map(|(n, c)| Row { name: n.into(), channel: c })
            .to_vec();
        let mut ui = Ui::new(app);
        ui.chosen = true;
        ui
    }

    /// Draws one page off screen at 1.5x and returns 0x00RRGGBB pixels.
    fn draw(ui: &mut Ui) -> (usize, usize, Vec<u32>) {
        unsafe {
            let (w, h) = ((SIZE.0 * 1.5) as i32, (SIZE.1 * 1.5) as i32);
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            let rt = factory
                .CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                    dpiX: 144.0,
                    dpiY: 144.0,
                    ..Default::default()
                })
                .unwrap();
            let dc = CreateCompatibleDC(None);
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            SelectObject(dc, bmp.into());
            rt.BindDC(dc, &RECT { left: 0, top: 0, right: w, bottom: h }).unwrap();
            ui.gfx = Some(Gfx::new(factory, rt.cast().unwrap()).unwrap());
            ui.paint(HWND::default());
            assert!(ui.gfx.take().is_some(), "drawing failed");
            let _ = GdiFlush();
            let px = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize).iter().map(|p| p & 0xffffff).collect();
            let _ = DeleteDC(dc);
            let _ = DeleteObject(bmp.into());
            (w as usize, h as usize, px)
        }
    }

    /// Set ARCTMIX_SHOTS to a folder to keep the pictures (used for the README).
    fn keep(w: usize, h: usize, px: &[u32], name: &str) {
        if let Some(dir) = std::env::var_os("ARCTMIX_SHOTS") {
            let mut out = format!("P6 {w} {h} 255\n").into_bytes();
            out.extend(px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]));
            std::fs::write(std::path::Path::new(&dir).join(format!("{}.ppm", name.to_lowercase())), out).unwrap();
        }
    }
    fn draw_shot(ui: &mut Ui, name: &str) {
        let (w, h, px) = draw(ui);
        keep(w, h, &px, name);
    }

    #[test]
    fn every_page_draws_and_keeps_its_controls_inside_the_window() {
        let mut ui = demo();
        for (page, name) in PAGES {
            ui.page = page;
            let (w, h, px) = draw(&mut ui);
            assert!(px.iter().filter(|p| **p == TEXT).count() > 200, "{name} has no text");
            for a in &ui.hots {
                assert!(a.r.left >= 0.0 && a.r.top >= 0.0 && a.r.right <= SIZE.0 && a.r.bottom <= SIZE.1, "{name}: {:?} leaves the window", a.act);
                assert!(a.r.right - a.r.left >= 24.0 && a.r.bottom - a.r.top >= 24.0, "{name}: {:?} is too small to hit", a.act);
                let sits_on_graph = |x: &Hot| x.drag == Drag::Graph;
                for b in &ui.hots {
                    let apart = a.r.right - b.r.left < 0.01 || b.r.right - a.r.left < 0.01 || a.r.bottom - b.r.top < 0.01 || b.r.bottom - a.r.top < 0.01;
                    assert!(a.act == b.act || apart || (sits_on_graph(a) && sits_on_graph(b)), "{name}: {:?} overlaps {:?}", a.act, b.act);
                }
            }
            keep(w, h, &px, name);
        }
    }

    #[test]
    fn colour_follows_frequency_and_carries_the_point_numbers() {
        assert_eq!((hue(1.0), hue(20.0), hue(20_000.0), hue(96_000.0)), (HUES[0], HUES[0], HUES[4], HUES[4]));
        assert_eq!(hue(20.0 * 1000f32.powf(0.25)), HUES[1], "the stops are evenly spread along the graph");
        let lum = |c: u32| {
            let l = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
            let c = rgb(c);
            0.2126 * l(c.r) + 0.7152 * l(c.g) + 0.0722 * l(c.b)
        };
        for i in 0..=100 {
            let c = hue(log_val(i as f32 / 100.0, 20.0, 20_000.0));
            assert!((lum(c) + 0.05) / (lum(ON_ACCENT) + 0.05) >= 4.5, "{c:06x}");
        }
    }

    #[test]
    fn a_restart_is_offered_only_for_a_version_in_place() {
        let mut ui = demo();
        ui.page = Page::Settings;
        let v = || "9.0.0".to_string();
        for state in [Update::Current, Update::Failed, Update::Stuck(v()), Update::Ready(v())] {
            ui.app.update = state.clone();
            draw(&mut ui);
            assert_eq!(ui.hots.iter().any(|h| h.act == Act::Restart), state == Update::Ready(v()), "{state:?}");
        }
        assert!(matches!(ui.click(Act::Restart), After::Restart));
    }

    #[test]
    fn the_microphones_equalizer_waits_to_be_turned_on() {
        let mut ui = demo();
        ui.page = Page::Equalizer;
        ui.channel = MIC;
        let has = |ui: &mut Ui, act| {
            draw(ui);
            ui.hots.iter().any(|h| h.act == act)
        };
        assert!(has(&mut ui, Act::MicEq) && !has(&mut ui, Act::Freq));
        assert!(matches!(ui.click(Act::MicEq), After::MicEq));
        ui.app.plugin = Installed::No;
        assert!(!has(&mut ui, Act::MicEq), "the plug-in comes first");
        ui.app.plugin = Installed::Yes;
        ui.app.mic_eq = true;
        assert!(has(&mut ui, Act::Freq) && !has(&mut ui, Act::MicEq) && !has(&mut ui, Act::Tuned));
        let others = ui.app.cfg.eq[..MIC].to_vec();
        type_in(&mut ui, Act::Tone(1), "3");
        assert_eq!((ui.app.cfg.eq[MIC].tone[1], &ui.app.cfg.eq[..MIC]), (3.0, &others[..]));
        ui.undo(false);
        assert_eq!(ui.app.cfg.eq[MIC], Eq::flat());
        ui.page = Page::Settings;
        assert!(has(&mut ui, Act::MicEq));
    }

    /// The page once said "installed" while Windows did not run the plug-in.
    #[test]
    fn only_a_running_plug_in_is_said_to_do_the_eq() {
        let mut ui = demo();
        for (state, label) in
            [(Installed::No, None), (Installed::Old, Some("Update plug-in")), (Installed::Off, Some("Turn on")), (Installed::Yes, Some("Remove plug-in"))]
        {
            ui.app.plugin = state;
            let (text, button) = ui.plugin();
            assert!(text.contains("do nothing"), "{state:?}: {text}");
            assert!(label.is_none() || button == label, "{state:?}: {button:?}");
            ui.page = Page::Mixer;
            draw(&mut ui);
            assert_eq!(ui.hots.iter().any(|h| h.act == Act::ChatMix), state == Installed::Yes, "the mixer says so too");
        }
    }

    #[test]
    fn controls_change_the_settings_they_show() {
        let mut ui = demo();
        ui.page = Page::Equalizer;
        draw(&mut ui);
        // drag point 3 to 2 kHz, -6 dB
        let b = ui.app.cfg.eq[0].bands[2];
        ui.down(graph_x(b.freq), graph_y(b.gain));
        assert_eq!(ui.app.cfg.eq[0].bands[2], b, "a plain press must not move the point");
        ui.moved(graph_x(2000.0), graph_y(-6.0));
        ui.up(graph_x(2000.0), graph_y(-6.0));
        let b = ui.app.cfg.eq[0].bands[2];
        assert!((b.freq - 2000.0).abs() < 5.0 && (b.gain + 6.0).abs() < 0.06, "{b:?}");
        assert_eq!(ui.app.cfg.eq[2], Eq::tuned(3.0), "other channels stay as they were");
        // outside the graph the values stop at their limits
        draw(&mut ui);
        ui.down(graph_x(b.freq), graph_y(b.gain));
        ui.moved(5000.0, -5000.0);
        ui.up(0.0, 0.0);
        assert_eq!((ui.app.cfg.eq[0].bands[2].freq, ui.app.cfg.eq[0].bands[2].gain), (20_000.0, 12.0));

        ui.page = Page::Mixer;
        ui.app.set_master(0.4);
        draw(&mut ui);
        let press = |ui: &mut Ui, act| {
            let r = ui.hots.iter().find(|h| h.act == act).unwrap().r;
            ui.down(r.left + 5.0, r.top + 5.0);
            ui.up(r.left + 5.0, r.top + 5.0)
        };
        press(&mut ui, Act::Lock);
        assert!(ui.app.cfg.lock_volume && ui.app.cfg.master == 1.0 && ui.app.cfg.volume == [1.0; 4]);
        ui.set_value(Act::Master, 0.3);
        ui.set_value(Act::Fader(1), 0.2);
        assert!(ui.app.cfg.master == 1.0 && (ui.app.cfg.volume[1] - 0.2).abs() < 1e-6, "the lock holds the master, not the mixer");
        press(&mut ui, Act::Lock);
        ui.set_value(Act::Master, 0.3);
        assert!((ui.app.cfg.master - 0.3).abs() < 1e-6);
        assert!(matches!(press(&mut ui, Act::App(1)), After::AppMenu(1)));
        assert!(matches!(press(&mut ui, Act::More(2)), After::MoreMenu(2)), "programs that do not fit stay reachable");
    }

    fn click_on(ui: &mut Ui, act: Act, drag: Drag) {
        draw(ui);
        let r = ui.hots.iter().find(|h| h.act == act && h.drag == drag).unwrap_or_else(|| panic!("{act:?}")).r;
        ui.down(r.left + 5.0, r.top + 5.0);
        ui.up(r.left + 5.0, r.top + 5.0);
    }
    fn type_in(ui: &mut Ui, act: Act, text: &str) {
        click_on(ui, act, Drag::Type);
        text.chars().for_each(|c| ui.typed(c));
        ui.key(0x0d, false);
    }

    #[test]
    fn every_slider_takes_a_typed_number() {
        let mut ui = demo();
        for (page, _) in PAGES {
            ui.page = page;
            draw(&mut ui);
            let sliders: Vec<Act> = ui.hots.iter().filter(|h| matches!(h.drag, Drag::Across | Drag::Up)).map(|h| h.act).collect();
            for act in sliders {
                let (text, shown) = match act {
                    Act::Freq => ("1.5k", "1500"),
                    Act::Gain | Act::Tone(_) => ("-3,2 dB", "-3.2"),
                    Act::Q => ("2.25", "2.25"),
                    Act::Boost => ("0.2", "0.2"),
                    Act::FieldSlide(_) => ("7", "7"),
                    _ => ("37%", "37"),
                };
                type_in(&mut ui, act, text);
                assert_eq!(ui.plain(act), shown, "{act:?}");
                type_in(&mut ui, act, "abc");
                click_on(&mut ui, act, Drag::Type);
                ui.typed('9');
                ui.key(0x1b, false);
                assert_eq!(ui.plain(act), shown, "{act:?}: neither letters nor Escape change it");
            }
        }
    }

    #[test]
    fn typed_numbers_stay_in_range() {
        let mut ui = demo();
        ui.page = Page::Equalizer;
        for (act, text, shown) in [
            (Act::Freq, "99999", "20000"),
            (Act::Freq, "1,500", "1500"),
            (Act::Freq, "-5", "20"),
            (Act::Gain, "90", "12.0"),
            (Act::Gain, "0.2", "0.2"),
            (Act::Gain, "\u{2212}2.5", "-2.5"),
            (Act::Q, "0", "0.10"),
            (Act::Level, "1e30", "100"),
            (Act::Boost, "nan", "0.0"),
            (Act::Boost, "-4", "-4.0"),
            (Act::Boost, "-40", "-12.0"),
        ] {
            type_in(&mut ui, act, text);
            assert_eq!(ui.plain(act), shown, "{act:?} {text}");
        }
    }

    #[test]
    fn a_click_elsewhere_or_tab_keeps_the_typed_number() {
        let mut ui = demo();
        ui.page = Page::Equalizer;
        click_on(&mut ui, Act::Freq, Drag::Type);
        "44x".chars().for_each(|c| ui.typed(c));
        ui.typed('\u{8}');
        ui.typed('0');
        click_on(&mut ui, Act::Channel(1), Drag::Click);
        assert_eq!((ui.app.cfg.eq[0].bands[0].freq, ui.channel), (440.0, 1), "and it belongs to the channel it was typed on");
        ui.channel = 0;
        click_on(&mut ui, Act::Freq, Drag::Type);
        "500".chars().for_each(|c| ui.typed(c));
        ui.key(9, false);
        assert_eq!((ui.app.cfg.eq[0].bands[0].freq, ui.focus), (500.0, Some(Act::Gain)));
        // on a slider reached by keyboard, a digit starts typing
        "-6".chars().for_each(|c| ui.typed(c));
        ui.key(0x0d, false);
        assert_eq!(ui.app.cfg.eq[0].bands[0].gain, -6.0);
    }

    #[test]
    fn undo_and_redo_walk_through_the_changes() {
        let mut ui = demo();
        let start = ui.app.cfg.clone();
        type_in(&mut ui, Act::Fader(2), "20");
        ui.page = Page::Equalizer;
        ui.channel = 1;
        draw(&mut ui);
        let b = ui.app.cfg.eq[1].bands[4];
        ui.down(graph_x(b.freq), graph_y(b.gain));
        for i in 1..20 {
            ui.moved(graph_x(b.freq + i as f32 * 20.0), graph_y(4.0));
        }
        ui.undo(false);
        assert_ne!(ui.app.cfg.eq[1].bands[4], b, "not while the mouse holds the point");
        ui.up(0.0, 0.0);
        click_on(&mut ui, Act::Flat, Drag::Click);
        ui.send_app("Discord", 3);
        let end = ui.app.cfg.clone();
        ui.page = Page::Settings;
        ui.undo(false);
        assert_eq!((ui.app.cfg.route("discord"), ui.app.apps[1].channel, ui.page), (1, 1, Page::Equalizer), "and shows the page it happened on");
        ui.undo(false);
        ui.undo(false);
        assert_eq!(ui.app.cfg.eq, start.eq, "a whole drag is one step");
        ui.undo(false);
        assert_eq!((&ui.app.cfg, ui.page), (&start, Page::Mixer));
        ui.undo(false);
        for _ in 0..5 {
            ui.undo(true);
        }
        assert_eq!(ui.app.cfg, end);
        ui.undo(false);
        type_in(&mut ui, Act::Freq, "100");
        let now = ui.app.cfg.clone();
        ui.undo(true);
        assert_eq!(ui.app.cfg, now, "a new change ends what can be repeated");
    }

    #[test]
    fn undo_leaves_volume_keys_and_the_dial_alone() {
        let mut ui = demo();
        ui.page = Page::Equalizer;
        type_in(&mut ui, Act::Tone(0), "5");
        for _ in 0..30 {
            ui.app.volume_key(-1);
        }
        ui.app.cfg.chatmix = 0.5;
        let quiet = ui.app.cfg.volume;
        ui.undo(false);
        assert_eq!((ui.app.cfg.eq[0].tone[0], ui.app.cfg.master, ui.app.cfg.volume, ui.app.cfg.chatmix), (2.0, 0.4, quiet, 0.5), "no sudden loudness");
    }

    #[test]
    fn undo_never_overrides_what_was_changed_outside_since() {
        let quieter = |ui: &mut Ui, n: u32| (0..n).for_each(|_| ui.outside(|a| a.volume_key(-1)));
        for again in [false, true] {
            let mut ui = demo();
            type_in(&mut ui, Act::Master, "60");
            if again {
                ui.undo(false);
            }
            quieter(&mut ui, 20);
            let now = ui.app.cfg.clone();
            ui.undo(again);
            assert_eq!(ui.app.cfg, now, "redo: {again}");
        }
        let mut ui = demo();
        type_in(&mut ui, Act::ChatMix, "30");
        ui.outside(|a| a.cfg.chatmix = -0.8);
        ui.undo(false);
        assert_eq!(ui.app.cfg.chatmix, -0.8);
        // unlocked in the window, then turned down
        ui.outside(|a| a.toggle_lock());
        click_on(&mut ui, Act::Lock, Drag::Click);
        quieter(&mut ui, 45);
        ui.undo(false);
        assert!((ui.app.cfg.master - 0.1).abs() < 1e-6 && !ui.app.cfg.lock_volume);
        // in the middle of a drag
        ui = demo();
        ui.page = Page::Equalizer;
        draw(&mut ui);
        let r = ui.hots.iter().find(|h| h.act == Act::Tone(1)).unwrap().r;
        ui.down(r.right - 20.0, r.top + 12.0);
        quieter(&mut ui, 30);
        ui.up(0.0, 0.0);
        ui.undo(false);
        assert_eq!((ui.app.cfg.master, ui.app.cfg.eq[0].tone[1]), (0.4, 0.0));
        // the base station's own menu
        ui = demo();
        ui.page = Page::Headset;
        click_on(&mut ui, Act::Field(2, 1), Drag::Click);
        ui.app.head.sidetone = 3;
        ui.undo(false);
        assert_eq!(ui.field(2), 3);
    }

    #[test]
    fn steps_that_change_nothing_are_not_kept() {
        let mut ui = demo();
        ui.send_app("Discord", 1);
        draw(&mut ui);
        let r = ui.hots.iter().find(|h| h.act == Act::Fader(2)).unwrap().r;
        let wheel = |ui: &mut Ui, n| ui.wheel(r.left + 5.0, r.top + 5.0, n);
        wheel(&mut ui, -1.0);
        wheel(&mut ui, 1.0);
        assert!(ui.undo.is_empty());
        ui.page = Page::Equalizer;
        draw(&mut ui);
        let r = ui.hots.iter().find(|h| h.act == Act::Tone(0)).unwrap().r;
        for c in [0, 1] {
            ui.channel = c;
            ui.wheel(r.left + 5.0, r.top + 5.0, 1.0);
        }
        assert_eq!(ui.undo.len(), 2, "two channels are two steps");
        click_on(&mut ui, Act::Freq, Drag::Type);
        ui.typed('1');
        click_on(&mut ui, Act::Freq, Drag::Type);
        assert!(ui.edit.as_ref().is_some_and(|e| e.text == "1"), "a click into the field keeps typing");
        ui.finish();
        ui.page = Page::Mixer;
        ui.app.toggle_lock();
        click_on(&mut ui, Act::Master, Drag::Type);
        assert!(ui.edit.is_none(), "a locked master takes no number");
    }

    #[test]
    fn a_turn_of_the_wheel_is_one_undo_step() {
        let mut ui = demo();
        draw(&mut ui);
        let r = ui.hots.iter().find(|h| h.act == Act::Fader(2)).unwrap().r;
        for _ in 0..5 {
            ui.wheel(r.left + 5.0, r.top + 5.0, -1.0);
        }
        ui.undo(false);
        assert!((ui.app.cfg.volume[2] - 0.7).abs() < 1e-6 && ui.undo.is_empty());
    }

    #[test]
    fn noise_cancelling_changes_from_the_status_screen() {
        let mut ui = demo();
        for (page, want) in [(Page::Mixer, 0), (Page::Equalizer, 1), (Page::Headset, 2)] {
            ui.page = page;
            click_on(&mut ui, Act::Anc, Drag::Click);
            assert_eq!(ui.field(0), want);
        }
        ui.undo(false);
        assert_eq!(ui.field(0), 1);
        ui.app.rival = true;
        draw(&mut ui);
        assert!(!ui.hots.iter().any(|h| h.act == Act::Anc), "the other software owns the headset");
    }

    #[test]
    fn a_point_grabbed_off_centre_does_not_jump() {
        let mut ui = demo();
        ui.page = Page::Equalizer;
        draw(&mut ui);
        let b = ui.app.cfg.eq[0].bands[2];
        let (x, y) = (graph_x(b.freq) + 8.0, graph_y(b.gain) - 6.0);
        ui.down(x, y);
        ui.moved(x, y);
        assert_eq!(ui.app.cfg.eq[0].bands[2], b);
        ui.moved(x, y + graph_y(1.0) - graph_y(0.0));
        ui.up(x, y);
        let now = ui.app.cfg.eq[0].bands[2];
        assert!(now.freq == b.freq && (now.gain - b.gain - 1.0).abs() < 0.06, "{now:?}");
    }

    #[test]
    fn programs_are_dragged_between_channels() {
        let mut ui = demo();
        draw(&mut ui);
        let r = ui.hots.iter().find(|h| h.act == Act::App(1)).unwrap().r;
        let (x, y) = (r.left + 20.0, r.top + 10.0);
        ui.down(x, y);
        ui.moved(x + 2.0, y);
        ui.app.apps.swap(0, 1);
        assert!(matches!(ui.up(x + 2.0, y), After::AppMenu(0)), "a shaky click opens the menu of the program that was pressed");
        ui.app.apps.swap(0, 1);
        let mut drop_at = |to: (f32, f32), escape: bool| {
            ui.down(x, y);
            ui.moved(to.0, to.1);
            draw(&mut ui);
            if escape {
                ui.key(0x1b, false);
            }
            assert!(matches!(ui.up(to.0, to.1), After::Nothing));
            ui.app.cfg.route("Discord")
        };
        let mid = |n| (strip(n).left + 70.0, 300.0);
        assert_eq!(drop_at(mid(3), true), 1, "Escape cancels");
        assert_eq!([drop_at(mid(0), false), drop_at(mid(5), false), drop_at((500.0, 620.0), false)], [1; 3], "only channels take programs");
        assert_eq!(drop_at(mid(3), false), 2);
        assert_eq!(ui.app.apps.iter().find(|a| a.name == "Discord").unwrap().channel, 2, "the row moves even while no sound runs");
    }

    #[test]
    fn taking_hold_of_a_knob_does_not_move_it() {
        let mut ui = demo();
        ui.app.set_master(0.8);
        draw(&mut ui);
        let r = ui.hots.iter().find(|h| h.act == Act::Master).unwrap().r;
        let (x, track) = (r.left + 30.0, r.bottom - r.top - 24.0);
        let at = |v: f32| r.bottom - 12.0 - v * track;
        ui.down(x, at(0.8) + 7.0);
        assert_eq!((ui.app.cfg.master, ui.app.cfg.volume[1]), (0.8, 0.8), "a press low on the knob pulls nothing down");
        ui.moved(x, at(0.9) + 7.0);
        assert!((ui.app.cfg.master - 0.9).abs() < 0.006, "it then follows the hand: {}", ui.app.cfg.master);
        ui.up(x, at(0.9));
        ui.down(x, at(0.5));
        assert!((ui.app.cfg.master - 0.5).abs() < 0.006, "the bare track still takes the fader there");
    }

    #[test]
    fn a_touchpad_scrolls_a_fader_like_a_wheel() {
        let mut ui = demo();
        draw(&mut ui);
        let r = ui.hots.iter().find(|h| h.act == Act::Fader(2)).unwrap().r;
        // two notches' worth, in the small pieces a precision touchpad sends
        for _ in 0..16 {
            ui.wheel(r.left + 5.0, r.top + 5.0, -15.0 / 120.0);
        }
        assert!((ui.app.cfg.volume[2] - 0.66).abs() < 1e-6, "{}", ui.app.cfg.volume[2]);
    }

    #[test]
    fn a_channel_track_ends_where_the_master_stops_the_fader() {
        let mut ui = demo();
        ui.app.set_master(0.4);
        let (w, _, px) = draw(&mut ui);
        // near the top of the track of strip n, where no knob is
        let top_of_track = |n: usize| px[252 * w + ((strip(n).left + 76.0) * 1.5) as usize];
        assert_eq!([top_of_track(0), top_of_track(4), top_of_track(5)], [LINE, CARD, LINE], "master, a channel, the microphone");
    }

    #[test]
    fn the_selected_point_stays_on_top_of_one_it_covers() {
        let mut ui = demo();
        ui.page = Page::Equalizer;
        ui.app.cfg.eq[0].bands[1] = ui.app.cfg.eq[0].bands[0];
        draw(&mut ui);
        let b = ui.app.cfg.eq[0].bands[0];
        ui.down(graph_x(b.freq), graph_y(b.gain));
        assert_eq!(ui.point, 0);
    }

    #[test]
    fn points_without_gain_sit_on_the_zero_line_and_keep_their_gain() {
        let mut ui = demo();
        ui.page = Page::Equalizer;
        ui.app.cfg.eq[0].bands[2].kind = Kind::LowPass;
        draw(&mut ui);
        let b = ui.app.cfg.eq[0].bands[2];
        ui.down(graph_x(b.freq), graph_y(0.0));
        assert_eq!(ui.point, 2);
        ui.moved(graph_x(2000.0), graph_y(9.0));
        ui.up(0.0, 0.0);
        ui.set_value(Act::Gain, 1.0);
        let now = ui.app.cfg.eq[0].bands[2];
        assert!((now.freq - 2000.0).abs() < 5.0 && now.gain == b.gain, "{now:?}");
    }

    #[test]
    fn arrows_move_the_point_that_has_the_focus_ring() {
        let mut ui = demo();
        ui.page = Page::Equalizer;
        draw(&mut ui);
        while ui.focus != Some(Act::Point(0)) {
            ui.key(9, false);
        }
        let before = ui.app.cfg.eq[0].bands;
        ui.wheel(graph_x(before[4].freq), graph_y(before[4].gain), 1.0);
        ui.key(0x26, false);
        let now = ui.app.cfg.eq[0].bands;
        assert!(now[0].gain > before[0].gain && now[4].gain == before[4].gain);
    }

    #[test]
    fn a_pick_gives_way_to_the_device() {
        let mut ui = demo();
        ui.pick(0, 0);
        assert_eq!(ui.field(0), 0, "shown before the device answers");
        ui.app.head.anc = 1;
        assert_eq!(ui.field(0), 1, "the headset's own button wins");
        ui.pick(0, 0);
        assert!(!ui.expired());
        ui.picked[0].as_mut().unwrap().1 -= HOLD;
        assert!(ui.expired() && !ui.expired(), "one repaint when an ignored pick runs out");
        assert_eq!(ui.field(0), 1);
    }

    #[test]
    fn headset_settings_stay_usable_without_the_plug_in() {
        let mut ui = demo();
        ui.page = Page::Headset;
        ui.app.plugin = Installed::No;
        draw(&mut ui);
        assert!(ui.hots.iter().any(|h| h.act == Act::Field(0, 0)));
        ui.app.rival = true;
        draw(&mut ui);
        assert!(!ui.hots.iter().any(|h| matches!(h.act, Act::Field(..) | Act::FieldSlide(_))), "the other software owns the headset");
    }

    #[test]
    fn enter_on_a_point_leads_to_its_controls_and_back() {
        let mut ui = demo();
        ui.page = Page::Equalizer;
        draw(&mut ui);
        (ui.point, ui.focus) = (4, Some(Act::Point(4)));
        ui.key(0x0d, false);
        assert_eq!((ui.focus, ui.point), (Some(Act::PointOn), 4));
        ui.key(9, false);
        ui.key(9, false);
        assert_eq!((ui.focus, ui.point), (Some(Act::Freq), 4));
        for _ in 0..3 {
            ui.key(9, true);
        }
        assert_eq!((ui.focus, ui.point), (Some(Act::Point(4)), 4));
    }

    #[test]
    fn a_drag_keeps_its_point_whatever_the_wheel_and_tab_do() {
        let mut ui = demo();
        ui.page = Page::Equalizer;
        ui.app.cfg.eq[0].bands[3].kind = Kind::Notch;
        draw(&mut ui);
        let before = ui.app.cfg.eq[0].bands;
        let ((x, y), over) = (dot_at(&before[3]), dot_at(&before[7]));
        ui.down(x, y);
        ui.moved(over.0, over.1);
        ui.wheel(over.0, over.1, 1.0);
        ui.key(9, false);
        ui.moved(over.0 + 20.0, over.1);
        ui.up(over.0 + 20.0, over.1);
        let now = ui.app.cfg.eq[0].bands;
        assert!(ui.point == 3 && now[7] == before[7] && now[0] == before[0]);
        assert!(now[3].q > before[3].q && now[3].freq > before[7].freq);
    }

    #[test]
    fn a_loaded_eq_is_one_undo_step_and_a_bad_one_changes_nothing() {
        let mut ui = demo();
        ui.page = Page::Equalizer;
        ui.app.cfg.eq[0].level = 0.4;
        let start = ui.app.cfg.clone();
        ui.load("no equalizer at all");
        assert!(ui.app.cfg == start && ui.note.is_some());
        ui.load(preset::BUILT_IN[0].1);
        assert!(ui.note.is_none() && ui.eq().boost == -5.8 && ui.eq().level == 0.4);
        draw(&mut ui);
        click_on(&mut ui, Act::Flat, Drag::Click);
        assert_eq!(ui.eq().boost, 0.0, "the preamp goes with its curve");
        ui.undo(false);
        ui.undo(false);
        assert_eq!(ui.app.cfg, start);
    }

    #[test]
    fn a_points_panel_shows_only_while_one_is_chosen() {
        let mut ui = Ui::new(App::demo());
        ui.page = Page::Equalizer;
        let panel = |ui: &mut Ui| {
            draw(ui);
            [Act::PointOn, Act::Freq, Act::Q].map(|a| ui.hots.iter().any(|h| h.act == a))
        };
        assert_eq!(panel(&mut ui), [false; 3], "none at the start");
        let b = ui.eq().bands[3];
        let (x, y) = (graph_x(b.freq), graph_y(b.gain));
        ui.wheel(x, y, 1.0);
        assert_eq!(panel(&mut ui), [false; 3], "only a click opens it");
        ui.down(x, y);
        ui.up(x, y);
        assert_eq!((panel(&mut ui), ui.point), ([true; 3], 3));
        let before = ui.app.cfg.clone();
        ui.down(GRAPH.left + 3.0, GRAPH.bottom - 3.0);
        ui.up(GRAPH.left + 3.0, GRAPH.bottom - 3.0);
        assert_eq!((panel(&mut ui), ui.app.cfg == before), ([false; 3], true), "an empty spot closes it");
        // the keyboard: Enter opens, Escape closes and stays on the point
        ui.focus = Some(Act::Point(5));
        ui.key(0x0d, false);
        assert_eq!((panel(&mut ui), ui.focus, ui.point), ([true; 3], Some(Act::PointOn), 5));
        ui.key(0x1b, false);
        assert_eq!((panel(&mut ui), ui.focus), ([false; 3], Some(Act::Point(5))));
    }

    #[test]
    fn holding_default_tuning_saves_it_and_a_click_loads_it() {
        let mut ui = demo();
        ui.page = Page::Equalizer;
        ui.load(preset::BUILT_IN[0].1);
        ui.app.cfg.eq[0].level = 0.4;
        let mine = ui.eq().clone();
        draw(&mut ui);
        let r = ui.hots.iter().find(|h| h.act == Act::Tuned).unwrap().r;
        let (x, y) = (r.left + 5.0, r.top + 5.0);
        let hold = |ui: &mut Ui| ui.pressed = Instant::now().checked_sub(LONG).unwrap();
        ui.down(x, y);
        assert!(!ui.holding(), "a click shows no fill");
        ui.pressed = Instant::now().checked_sub(LONG / 2).unwrap();
        assert!(ui.holding() && ui.hold() < 1.0 && ui.app.cfg.tuned[0].is_none(), "filling, not saved yet");
        draw_shot(&mut ui, "hold");
        ui.moved(x, y + 100.0);
        hold(&mut ui);
        assert!(!ui.holding() && ui.app.cfg.tuned[0].is_none(), "not after sliding off");
        ui.moved(x, y);
        let steps = ui.undo.len();
        assert!(ui.holding() && ui.holding() && ui.undo.len() == steps + 1, "once per press");
        draw_shot(&mut ui, "saved");
        ui.up(x, y);
        assert_eq!((ui.eq(), ui.app.cfg.tuned[1].is_none()), (&mine, true), "letting go changes nothing, nor do other channels");

        click_on(&mut ui, Act::Flat, Drag::Click);
        ui.app.cfg.eq[0].level = 0.7;
        click_on(&mut ui, Act::Tuned, Drag::Click);
        assert_eq!(ui.eq(), &Eq { level: 0.7, ..mine.clone() }, "with its preamp, but smart volume stays");
        ui.set_default(false);
        click_on(&mut ui, Act::Tuned, Drag::Click);
        assert_eq!(ui.eq().bands, Eq::factory(0).bands);
        ui.undo(false);
        ui.undo(false);
        assert!(ui.app.cfg.tuned[0].is_some(), "undo brings a replaced default back");
    }

    #[test]
    fn keyboard_reaches_and_moves_every_slider() {
        let mut ui = demo();
        draw(&mut ui);
        for _ in 0..ui.hots.len() {
            ui.key(9, false);
            if ui.focus == Some(Act::ChatMix) {
                break;
            }
        }
        assert_eq!(ui.focus, Some(Act::ChatMix));
        ui.key(0x27, false);
        assert!(ui.app.cfg.chatmix > 0.0);
        assert!(ui.focused().is_some_and(|r| r.top > 560.0), "menus open at the focused control");
        ui.down(500.0, 70.0);
        assert!(ui.focused().is_none(), "and at the mouse again once it is used");
    }
}
