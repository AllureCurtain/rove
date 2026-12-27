use std::time::Duration;

use gpui::{
    Action, AppContext, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions, WindowBounds,
    WindowOptions,
};
use tokio::runtime::Runtime;

use super::api::Api;
use super::server::Server;
use super::shell::Desktop;
use crate::theme;

gpui::actions!(
    rove,
    [Quit, OpenFolder, NewSession, Search, Refresh, ToggleSidebar]
);

/// Launch the native workspace window with one authenticated embedded API.
pub fn run() -> anyhow::Result<()> {
    let runtime = Runtime::new()?;
    let server = runtime.block_on(Server::start())?;
    let api = Api::new(server.addr, server.token.clone()).map_err(anyhow::Error::msg)?;
    let handle = runtime.handle().clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            // macOS may terminate inside the platform event loop. Drain the API in
            // the quit callback itself, before GPUI's short async cleanup deadline.
            let mut server = Some(server);
            let shutdown = handle.clone();
            cx.on_app_quit(move |_| {
                if let Some(server) = server.take() {
                    shutdown.block_on(server.shutdown());
                }
                std::future::ready(())
            })
            .detach();
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            gpui_kit::init(cx);
            gpui_kit::component::set_locale("zh-CN");
            theme::install(cx);
            let binding = |key, action: Box<dyn Action>| {
                KeyBinding::load(key, action, None, false, None, cx).expect("valid Rove shortcut")
            };
            cx.bind_keys([
                binding("secondary-q", Box::new(Quit)),
                binding("secondary-o", Box::new(OpenFolder)),
                binding("secondary-n", Box::new(NewSession)),
                binding("secondary-k", Box::new(Search)),
                binding("secondary-r", Box::new(Refresh)),
                binding("secondary-b", Box::new(ToggleSidebar)),
            ]);
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.set_menus([
                Menu::new("Rove").items([MenuItem::action("退出 Rove", Quit)]),
                Menu::new("工作区").items([
                    MenuItem::action("打开文件夹…", OpenFolder),
                    MenuItem::action("新建会话", NewSession),
                    MenuItem::action("搜索会话", Search),
                    MenuItem::action("刷新", Refresh),
                    MenuItem::action("切换侧边栏", ToggleSidebar),
                ]),
            ]);
            let options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Rove".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    gpui::size(gpui::px(1200.), gpui::px(800.)),
                    cx,
                ))),
                window_min_size: Some(gpui::size(gpui::px(760.), gpui::px(600.))),
                ..Default::default()
            };
            if gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| Desktop::new(api, handle, window, cx))
            })
            .is_err()
            {
                eprintln!("Rove could not open a native window. Check the display and GPU driver.");
                cx.quit();
                return;
            }
            cx.activate(true);
        });
    runtime.shutdown_timeout(Duration::from_secs(1));
    Ok(())
}
