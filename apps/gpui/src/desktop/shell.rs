//! Workspace navigation and session selection. Retain unsent drafts per session.
use std::collections::HashMap;
use std::path::PathBuf;

use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, Context, Div, Entity, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, ParentElement, PathPromptOptions, Render, SharedString,
    StatefulInteractiveElement, Styled, Window,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Disableable, IconName, Sizable};
use tokio::runtime::Handle;

use super::api::Api;
use super::application::{NewSession, OpenFolder, Refresh, Search, ToggleSidebar};
use super::session::{Draft, Session, SessionChanged};
use crate::generated::{ProductSession, ProductSessionStatus, ProductWorkspace};

pub(super) struct Desktop {
    api: Api,
    runtime: Handle,
    root: FocusHandle,
    search: Entity<InputState>,
    folders: Vec<ProductWorkspace>,
    workspace: String,
    sessions: Vec<ProductSession>,
    pub(super) current: Option<Entity<Session>>,
    drafts: HashMap<String, Draft>,
    busy: bool,
    error: Option<&'static str>,
    sidebar: bool,
}

enum Navigation {
    Reload,
    Folder(PathBuf),
    Select(String),
    Create,
}

struct Catalog {
    folders: Vec<ProductWorkspace>,
    workspace: String,
    sessions: Vec<ProductSession>,
    created: Option<String>,
}

impl Catalog {
    async fn load(
        api: Api,
        mut workspace: String,
        action: Navigation,
    ) -> Result<Self, &'static str> {
        let mut created = None;
        match action {
            Navigation::Folder(path) => {
                let path = path.to_str().ok_or("文件夹名称无法识别。")?;
                workspace = api.create_workspace(path).await?.id;
            }
            Navigation::Select(id) => workspace = id,
            Navigation::Create => created = Some(api.create_session(&workspace).await?.id),
            Navigation::Reload => {}
        }
        let folders = api.workspaces().await?;
        if !folders.iter().any(|folder| folder.id == workspace) {
            workspace = folders
                .first()
                .map(|folder| folder.id.clone())
                .unwrap_or_default();
        }
        let sessions = if workspace.is_empty() {
            Vec::new()
        } else {
            api.sessions(&workspace).await?
        };
        Ok(Self {
            folders,
            workspace,
            sessions,
            created,
        })
    }
}

impl Desktop {
    pub(super) fn new(
        api: Api,
        runtime: Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索会话")
                .clean_on_escape()
        });
        cx.subscribe_in(&search, window, |view, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. })
                && !view.search.read(cx).is_composing()
                && let Some(session) = view.matches(cx).first()
            {
                let id = session.id.clone();
                view.open(&id, window, cx);
            }
            cx.notify();
        })
        .detach();
        let root = cx.focus_handle();
        root.focus(window, cx);
        let mut view = Self {
            api,
            runtime,
            root,
            search,
            folders: vec![],
            workspace: String::new(),
            sessions: vec![],
            current: None,
            drafts: HashMap::new(),
            busy: false,
            error: None,
            sidebar: true,
        };
        view.navigate(Navigation::Reload, window, cx);
        view
    }

    fn locked(&self, cx: &App) -> bool {
        self.busy
            || self
                .current
                .as_ref()
                .is_some_and(|view| view.read(cx).busy())
    }

    fn matches(&self, cx: &App) -> Vec<&ProductSession> {
        let query = self.search.read(cx).value().trim().to_lowercase();
        self.sessions
            .iter()
            .filter(|s| query.is_empty() || s.title.to_lowercase().contains(&query))
            .collect()
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked(cx) {
            return;
        }
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("打开工作区".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = picker.await;
            let _ = view.update_in(cx, |view, window, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        view.navigate(Navigation::Folder(path), window, cx);
                    }
                }
                Ok(Ok(None)) => {}
                _ => {
                    view.error = Some("无法打开文件夹选择器。");
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn navigate(&mut self, action: Navigation, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked(cx) || (matches!(action, Navigation::Create) && self.workspace.is_empty()) {
            return;
        }
        self.busy = true;
        if let Some(current) = &self.current {
            current.update(cx, |session, cx| {
                session.navigating = true;
                cx.notify();
            });
        }
        self.error = None;
        cx.notify();
        let task = self.runtime.spawn(Catalog::load(
            self.api.clone(),
            self.workspace.clone(),
            action,
        ));
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await.unwrap_or(Err("无法读取工作区，请刷新重试。"));
            let _ = this.update_in(cx, |view, window, cx| {
                view.busy = false;
                if let Some(current) = &view.current {
                    current.update(cx, |session, cx| {
                        session.navigating = false;
                        cx.notify();
                    });
                }
                match result {
                    Ok(catalog) => view.apply(catalog, window, cx),
                    Err(message) => view.error = Some(message),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply(&mut self, catalog: Catalog, window: &mut Window, cx: &mut Context<Self>) {
        let switched = self.workspace != catalog.workspace;
        self.workspace = catalog.workspace;
        self.folders = catalog.folders;
        self.sessions = catalog.sessions;
        if switched || catalog.created.is_some() {
            self.search
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        let active = self
            .current
            .as_ref()
            .map(|current| current.read(cx).id.as_str());
        if catalog.created.is_none()
            && !switched
            && let Some(session) = self.sessions.iter().find(|s| Some(s.id.as_str()) == active)
        {
            if let Some(current) = &self.current {
                current.update(cx, |view, cx| view.metadata(session, cx));
            }
            return;
        }
        let target = catalog
            .created
            .or_else(|| self.sessions.first().map(|s| s.id.clone()));
        self.close(cx);
        if let Some(id) = target {
            self.open(&id, window, cx);
        }
    }

    fn close(&mut self, cx: &App) {
        if let Some(entity) = self.current.take() {
            let session = entity.read(cx);
            let draft = session.draft(cx);
            if !draft.is_empty() {
                self.drafts.insert(session.id.clone(), draft);
            }
        }
    }

    fn open(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked(cx) {
            return;
        }
        if let Some(current) = &self.current
            && current.read(cx).id == id
        {
            current.update(cx, |session, cx| session.focus(window, cx));
            return;
        }
        let Some(index) = self.sessions.iter().position(|s| s.id == id) else {
            return;
        };
        self.close(cx);
        let draft = self.drafts.remove(id).unwrap_or_default();
        let entity = cx.new(|cx| {
            Session::new(
                self.api.clone(),
                self.runtime.clone(),
                &self.sessions[index],
                draft,
                window,
                cx,
            )
        });
        cx.subscribe_in(
            &entity,
            window,
            |view, _, _: &SessionChanged, window, cx| {
                view.navigate(Navigation::Reload, window, cx);
            },
        )
        .detach();
        cx.observe(&entity, |_, _, cx| cx.notify()).detach();
        self.current = Some(entity);
        cx.notify();
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked(cx) {
            return;
        }
        if let Some(current) = &self.current {
            current.update(cx, |s, cx| s.refresh(window, cx));
        }
        self.navigate(Navigation::Reload, window, cx);
    }

    fn rail(&self, cx: &Context<Self>) -> Div {
        let locked = self.locked(cx);
        let theme = cx.theme();
        let matches = self.matches(cx);
        let active = self.current.as_ref().map(|s| s.read(cx).id.as_str());
        let folders = gpui::div()
            .id("folders")
            .overflow_y_scroll()
            .max_h(gpui::px(190.))
            .children(self.folders.iter().map(|folder| {
                let id = folder.id.clone();
                Button::new(SharedString::from(id.clone()))
                    .ghost()
                    .w_full()
                    .justify_start()
                    .icon(if self.workspace == id {
                        IconName::FolderOpen
                    } else {
                        IconName::Folder
                    })
                    .label(folder.display_name.clone())
                    .tooltip(folder.canonical_root.clone())
                    .when(self.workspace == id, |b| b.bg(theme.background))
                    .disabled(locked)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if view.workspace != id {
                            view.navigate(Navigation::Select(id.clone()), window, cx);
                        }
                    }))
            }));
        let sessions = gpui::div()
            .id("sessions")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .when(matches.is_empty() && !self.busy, |list| {
                list.child(
                    gpui::div()
                        .px_3()
                        .py_2()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(if self.sessions.is_empty() {
                            "还没有会话"
                        } else {
                            "没有匹配的会话"
                        }),
                )
            })
            .children(matches.iter().map(|s| {
                let id = s.id.clone();
                let selected = Some(id.as_str()) == active;
                let badge = match s.status {
                    ProductSessionStatus::Running => "进行中",
                    ProductSessionStatus::Error => "出错",
                    ProductSessionStatus::NeedsAttention => "待处理",
                    ProductSessionStatus::Archived => "已归档",
                    ProductSessionStatus::Idle if self.drafts.contains_key(&id) => "草稿",
                    ProductSessionStatus::Idle => "",
                };
                let label = if badge.is_empty() {
                    s.title.clone()
                } else {
                    format!("{badge} · {}", s.title)
                };
                Button::new(SharedString::from(id.clone()))
                    .w_full()
                    .justify_start()
                    .ghost()
                    .label(label)
                    .tooltip(s.title.clone())
                    .when(selected, |b| b.primary())
                    .disabled(locked)
                    .on_click(cx.listener(move |view, _, window, cx| view.open(&id, window, cx)))
            }));
        gpui::div()
            .w(gpui::px(275.))
            .flex_none()
            .flex()
            .flex_col()
            .h_full()
            .gap_2()
            .p_3()
            .bg(theme.muted)
            .child(
                gpui::div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .child(
                        gpui::div()
                            .font_weight(FontWeight::BOLD)
                            .text_lg()
                            .child("Rove"),
                    )
                    .child(
                        Button::new("open")
                            .ghost()
                            .small()
                            .icon(IconName::FolderOpen)
                            .label("打开文件夹")
                            .disabled(locked)
                            .on_click(cx.listener(|view, _, w, cx| view.choose(w, cx))),
                    ),
            )
            .child(folders)
            .child(gpui::div().h_px().bg(theme.border).my_1())
            .child(
                Button::new("create")
                    .w_full()
                    .icon(IconName::Plus)
                    .label("新建会话")
                    .disabled(locked || self.workspace.is_empty())
                    .on_click(
                        cx.listener(|view, _, w, cx| view.navigate(Navigation::Create, w, cx)),
                    ),
            )
            .child(
                Input::new(&self.search)
                    .id("session-search")
                    .aria_label("搜索会话")
                    .prefix(IconName::Search)
                    .cleanable(true),
            )
            .child(sessions)
    }
}

impl Render for Desktop {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self
            .current
            .as_ref()
            .map(|s| s.read(cx).title.clone())
            .unwrap_or_else(|| "工作区".into());
        let locked = self.locked(cx);
        let folder = self.folders.iter().find(|f| f.id == self.workspace);
        let header = gpui::div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_4()
            .h(gpui::px(46.))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("sidebar")
                    .small()
                    .ghost()
                    .icon(IconName::PanelLeft)
                    .accessibility_label("切换侧边栏")
                    .tooltip("切换侧边栏")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.sidebar = !view.sidebar;
                        cx.notify();
                    })),
            )
            .when_some(folder, |d, f| {
                d.child(
                    gpui::div()
                        .max_w_48()
                        .truncate()
                        .text_color(cx.theme().muted_foreground)
                        .child(f.display_name.clone()),
                )
                .child(IconName::ChevronRight)
            })
            .child(
                gpui::div()
                    .flex_1()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                Button::new("reload")
                    .small()
                    .ghost()
                    .icon(IconName::RefreshCw)
                    .accessibility_label("刷新")
                    .tooltip("刷新")
                    .loading(self.busy)
                    .disabled(locked)
                    .on_click(cx.listener(|view, _, w, cx| view.refresh(w, cx))),
            );
        let panel = gpui::div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(header)
            .when_some(self.error, |d, message| {
                d.child(
                    gpui::div()
                        .px_5()
                        .py_2()
                        .text_color(cx.theme().danger)
                        .child(message),
                )
            })
            .when_some(self.current.clone(), |d, session| d.child(session))
            .when(self.current.is_none(), |d| {
                d.child(
                    gpui::div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_4()
                        .child(
                            gpui::div()
                                .text_2xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(if self.busy {
                                    "正在读取工作区…"
                                } else if folder.is_none() {
                                    "打开项目，开始工作"
                                } else {
                                    "开始新会话"
                                }),
                        )
                        .when(!self.busy, |d| {
                            d.child(if folder.is_none() {
                                Button::new("open-first")
                                    .primary()
                                    .icon(IconName::FolderOpen)
                                    .label("打开文件夹")
                                    .on_click(cx.listener(|view, _, w, cx| view.choose(w, cx)))
                            } else {
                                Button::new("first-session")
                                    .primary()
                                    .icon(IconName::Plus)
                                    .label("新建会话")
                                    .on_click(cx.listener(|view, _, w, cx| {
                                        view.navigate(Navigation::Create, w, cx)
                                    }))
                            })
                        }),
                )
            });
        gpui::div()
            .size_full()
            .flex()
            .track_focus(&self.root)
            .text_sm()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|view, _: &OpenFolder, w, cx| view.choose(w, cx)))
            .on_action(
                cx.listener(|view, _: &NewSession, w, cx| view.navigate(Navigation::Create, w, cx)),
            )
            .on_action(cx.listener(|view, _: &Refresh, w, cx| view.refresh(w, cx)))
            .on_action(cx.listener(|view, _: &ToggleSidebar, _, cx| {
                view.sidebar = !view.sidebar;
                cx.notify();
            }))
            .on_action(cx.listener(|view, _: &Search, w, cx| {
                view.sidebar = true;
                view.search.update(cx, |s, cx| s.focus(w, cx));
                cx.notify();
            }))
            .when(self.sidebar, |d| d.child(self.rail(cx)))
            .child(panel)
    }
}
