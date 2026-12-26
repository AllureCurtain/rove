//! Native and WASM launchers for the isolated window.
#[cfg(not(target_family = "wasm"))]
use crate::measure;
#[cfg(target_family = "wasm")]
use crate::transcript::ready;
use crate::{theme, transcript::Transcript};
use gpui::{prelude::*, *};

pub(super) const INITIAL_HEIGHT: Pixels = px(800.);

fn open(
    cx: &mut App,
    #[cfg(not(target_family = "wasm"))] start: Option<std::time::Instant>,
) -> gpui::Result<()> {
    gpui_kit::init(cx);
    theme::install(cx);
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Rove GPUI".into()),
            ..Default::default()
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1280.), INITIAL_HEIGHT),
            cx,
        ))),
        ..Default::default()
    };
    #[cfg(target_family = "wasm")]
    if crate::catalog::requested_catalog() {
        gpui_kit::open_window(options, cx, move |window, cx| {
            window.on_next_frame(|_, _| ready());
            cx.new(|cx| crate::catalog::Catalog::new(window, cx))
        })?;
        cx.activate(true);
        return Ok(());
    }
    #[cfg(target_family = "wasm")]
    if let Some(job) = crate::job::requested_job() {
        gpui_kit::open_window(options, cx, move |window, cx| {
            window.on_next_frame(|_, _| ready());
            cx.new(|cx| crate::job::JobView::new(job, window, cx))
        })?;
        cx.activate(true);
        return Ok(());
    }
    gpui_kit::open_window(options, cx, |window, cx| {
        #[cfg(target_family = "wasm")]
        window.on_next_frame(|_, _| ready());
        cx.new(|cx| {
            let view = Transcript::new(window, cx);
            #[cfg(target_family = "wasm")]
            crate::accessibility::connect(window, cx);
            #[cfg(not(target_family = "wasm"))]
            if let Some(start) = start {
                measure::start(window, cx, start);
            }
            view
        })
    })?;
    cx.activate(true);
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
pub fn run() {
    let start = std::env::args_os()
        .any(|arg| arg == "--measure")
        .then(std::time::Instant::now);
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            if open(cx, start).is_err() {
                eprintln!("Rove GPUI could not open a window. Check the display and GPU driver.");
                cx.quit();
            }
        });
}

#[cfg(target_family = "wasm")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn run(font: Vec<u8>, mono: Vec<u8>) {
    use gpui_kit::web::{CanvasFontFallback, WebBackendPreference, WebPlatform};
    gpui_kit::platform::web_init();
    let platform = WebPlatform::new_with_backend_and_font_fallback(
        false,
        WebBackendPreference::Auto,
        CanvasFontFallback::EmojiAndCjk,
    );
    Application::with_platform(std::rc::Rc::new(platform))
        .with_assets(gpui_kit::assets::Assets::default())
        .run(move |cx| {
            cx.text_system()
                .add_fonts(vec![font.into(), mono.into()])
                .expect("GPUI font initialization failed");
            open(cx).expect("GPUI window initialization failed");
        });
}
