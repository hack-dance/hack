//! Config › Overview: what runs on `hack up` and `hack down`, and the routes
//! of the selected instance. Read-only; links jump to the editors.

use std::collections::HashMap;

use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement as _, SharedString, Styled as _, div,
    prelude::*, px,
};
use hack_desktop_core::config_edit::{
    JsonPath,
    json::Node,
    lifecycle::{self, Stage, Step},
    validate::DocKind,
};
use hack_desktop_ui::{
    components::{StyledExt as _, Ui, icon},
    icons::Glyph,
    tokens::{space, text},
};

use super::{Section, mono, muted, strong, text_link};
use crate::view::HackApp;

const ROUTE_W: gpui_kit::Pixels = px(320.);

/// One tile of a lane.
struct Tile {
    title: &'static str,
    items: Vec<String>,
    glyph: Glyph,
    /// Hack's own step (start or stop the services), drawn in the selection tint.
    own: bool,
    /// The count to show when it isn't the number of items.
    count: Option<usize>,
    empty: &'static str,
}

impl HackApp {
    pub(super) fn config_overview(
        &self,
        root: &Node,
        kind: DocKind,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let steps = lifecycle::read(root, kind);
        let names = |stage: Stage| -> Vec<String> {
            steps
                .iter()
                .filter(|step: &&Step| step.stage == stage)
                .map(|step| {
                    // A blank name runs unnamed: show what runs instead.
                    if step.name.trim().is_empty() {
                        step.command.shown()
                    } else {
                        lifecycle::shown(&step.name)
                    }
                })
                .collect()
        };
        // Live routes and state belong to the sidebar's instance; use them
        // only when Config is showing that same checkout and branch.
        let same_instance = self
            .selected_root()
            .is_some_and(|(root, _)| root == self.config.selection.root);
        let detail = self
            .model
            .detail()
            .filter(|detail| same_instance && detail.branch == self.config.selection.branch);
        let live: Vec<(String, Option<String>, bool)> = detail
            .as_ref()
            .map(|detail| {
                detail
                    .services
                    .iter()
                    .map(|service| (service.name.clone(), service.route.clone(), service.running))
                    .collect()
            })
            .unwrap_or_default();
        let file_services: Vec<String> = root
            .get(&JsonPath::parse("/services"))
            .map(|services| {
                services
                    .members()
                    .iter()
                    .map(|member| member.key.clone())
                    .collect()
            })
            .unwrap_or_default();
        let services = if file_services.is_empty() {
            live.iter().map(|(name, ..)| name.clone()).collect()
        } else {
            file_services.clone()
        };
        let up = [
            Tile {
                title: "Before start",
                items: names(Stage::BeforeStart),
                glyph: Glyph::Play,
                own: false,
                count: None,
                empty: "Nothing runs here",
            },
            Tile {
                title: "Keeps running",
                items: names(Stage::KeepsRunning),
                glyph: Glyph::Restart,
                own: false,
                count: None,
                empty: "Nothing runs here",
            },
            Tile {
                title: "Start services",
                items: services.clone(),
                glyph: Glyph::Container,
                own: true,
                count: None,
                empty: "No services",
            },
            Tile {
                title: "After start",
                items: names(Stage::AfterStart),
                glyph: Glyph::Play,
                own: false,
                count: None,
                empty: "Nothing runs here",
            },
        ];
        let down = [
            Tile {
                title: "Before stop",
                items: names(Stage::BeforeStop),
                glyph: Glyph::Play,
                own: false,
                count: None,
                empty: "Nothing runs here",
            },
            Tile {
                title: "Stop services",
                count: Some(services.len()),
                items: if services.is_empty() {
                    Vec::new()
                } else {
                    vec![format!("all {} services", services.len())]
                },
                glyph: Glyph::Container,
                own: true,
                empty: "No services",
            },
            Tile {
                title: "After stop",
                items: names(Stage::AfterStop),
                glyph: Glyph::Play,
                own: false,
                count: None,
                empty: "Nothing runs here",
            },
        ];
        let instance = self.instance_label();
        let mut body = div()
            .flex()
            .flex_col()
            .gap(space::S7)
            .pb(space::S7)
            .child(
                div()
                    .type_step(text::HEADLINE)
                    .text_color(ui.p.text_primary)
                    .child("Overview"),
            )
            .children(self.convert_panel(ui, cx))
            .child(section_head(
                "When you run hack up",
                "Steps run on this computer, left to right. A failing step stops the run.",
                Some((
                    "config-overview-lifecycle",
                    "Edit lifecycle",
                    Section::Lifecycle,
                )),
                ui,
                cx,
            ))
            .child(lane(up, ui))
            .child(section_head("When you run hack down", "", None, ui, cx))
            .child(lane(down, ui))
            .child(section_head(
                &format!("Routes on {instance}"),
                "The branch prefix is added for you.",
                Some((
                    "config-overview-services",
                    "Edit services and routes",
                    Section::Services,
                )),
                ui,
                cx,
            ));
        body = body.child(self.overview_routes(root, kind, &services, &live, ui));
        div()
            .id("config-overview")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(body)
            .into_any_element()
    }

    fn overview_routes(
        &self,
        root: &Node,
        kind: DocKind,
        services: &[String],
        live: &[(String, Option<String>, bool)],
        ui: &Ui,
    ) -> AnyElement {
        let mut rows = div().flex().flex_col();
        if services.is_empty() {
            return rows
                .child(muted(
                    match kind {
                        DocKind::Native => "This file has no services yet.",
                        DocKind::Legacy => "Services are in docker-compose.yml.",
                    },
                    ui,
                ))
                .into_any_element();
        }
        // Lookups built once, each keeping the first match, so a file with
        // many services and routes renders in linear time.
        let mut live_by: HashMap<&str, &(String, Option<String>, bool)> = HashMap::new();
        for entry in live {
            live_by.entry(entry.0.as_str()).or_insert(entry);
        }
        let route_members = root
            .get(&JsonPath::parse("/routes/http"))
            .map(Node::members)
            .unwrap_or_default();
        let mut hostnames: HashMap<&str, Option<String>> = HashMap::new();
        let mut ports: HashMap<&str, serde_json::Value> = HashMap::new();
        for member in route_members {
            let Some(service) = member
                .value
                .get(&JsonPath::parse("/service"))
                .and_then(Node::as_str)
            else {
                continue;
            };
            hostnames.entry(service).or_insert_with(|| {
                member
                    .value
                    .get(&JsonPath::parse("/hostname"))
                    .and_then(Node::as_str)
                    .map(ToOwned::to_owned)
            });
            if let Some(port) = member.value.get(&JsonPath::parse("/port")) {
                ports.entry(service).or_insert_with(|| port.to_value());
            }
        }
        let mut service_nodes: HashMap<&str, &Node> = HashMap::new();
        for member in root
            .get(&JsonPath::parse("/services"))
            .map(Node::members)
            .unwrap_or_default()
        {
            service_nodes
                .entry(member.key.as_str())
                .or_insert(&member.value);
        }
        for name in services {
            let live_entry = live_by.get(name.as_str()).copied();
            let running = live_entry.is_some_and(|(_, _, running)| *running);
            // Not running here: the route's hostname as the file writes it.
            let route = live_entry
                .and_then(|(_, route, _)| route.clone())
                .or_else(|| hostnames.get(name.as_str()).cloned().flatten());
            let port = ports.get(name.as_str()).map(|port| format!(":{port}"));
            let needs: Vec<String> = service_nodes
                .get(name.as_str())
                .and_then(|service| service.get(&JsonPath::parse("/depends_on")))
                .map(|depends| {
                    depends
                        .items()
                        .iter()
                        .filter_map(|item| {
                            item.get(&JsonPath::parse("/service"))
                                .or_else(|| item.get(&JsonPath::parse("/job")))
                                .and_then(Node::as_str)
                                .map(ToOwned::to_owned)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let host = route.map_or_else(
                || mono("internal only", ui).text_color(ui.p.text_muted),
                |route| {
                    mono(
                        route
                            .trim_start_matches("https://")
                            .trim_start_matches("http://")
                            .to_owned(),
                        ui,
                    )
                },
            );
            rows = rows.child(
                div()
                    .h(px(36.))
                    .flex()
                    .items_center()
                    .gap(space::S6)
                    .hairline_b(ui.p.border)
                    .child(host.w(ROUTE_W).flex_shrink_0().truncate())
                    .child(icon(Glyph::ChevronRight, px(14.), ui.p.text_muted))
                    .child(
                        div()
                            .w(px(200.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(space::S4)
                            .child(div().size(px(8.)).rounded_full().bg(if running {
                                ui.p.states.running.dot
                            } else {
                                ui.p.states.stopped.dot
                            }))
                            .child(strong(name.clone(), ui))
                            .children(port.map(|port| muted(port, ui))),
                    )
                    .when(kind == DocKind::Native, |row| {
                        row.child(muted("needs", ui).w(px(56.)))
                            .child(if needs.is_empty() {
                                muted("no dependencies", ui)
                            } else {
                                div().flex().gap(space::S2).children(needs.into_iter().map(
                                    |need| {
                                        div()
                                            .px(space::S4)
                                            .h(px(24.))
                                            .flex()
                                            .items_center()
                                            .rounded(px(4.))
                                            .hairline(ui.p.border_strong)
                                            .type_step(text::SMALL)
                                            .text_color(ui.p.text_primary)
                                            .child(need)
                                    },
                                ))
                            })
                    }),
            );
        }
        rows.into_any_element()
    }
}

fn section_head(
    title: &str,
    note: &str,
    link: Option<(&'static str, &'static str, Section)>,
    ui: &Ui,
    cx: &mut Context<HackApp>,
) -> gpui_kit::Div {
    div()
        .flex()
        .items_baseline()
        .gap(space::S4)
        .child(strong(title.to_owned(), ui))
        .child(muted(note.to_owned(), ui).flex_1().min_w_0().truncate())
        .children(link.map(|(id, label, section)| {
            text_link(SharedString::from(id), label, ui).on_click(cx.listener(
                move |app, _, _, cx| {
                    app.config.section = section;
                    cx.notify();
                },
            ))
        }))
}

fn lane<const N: usize>(tiles: [Tile; N], ui: &Ui) -> gpui_kit::Div {
    let mut row = div().flex().items_stretch().gap(space::S4);
    for (index, tile) in tiles.into_iter().enumerate() {
        if index > 0 {
            row = row.child(div().flex().items_center().child(icon(
                Glyph::ChevronRight,
                px(14.),
                ui.p.text_muted,
            )));
        }
        let listed = tile.items.len();
        let count = tile.count.unwrap_or(listed);
        let mut card = div()
            .flex_1()
            .min_w_0()
            .p(space::S6)
            .rounded(px(4.))
            .bg(if tile.own {
                ui.p.selection
            } else {
                ui.p.surface_1
            })
            .flex()
            .flex_col()
            .gap(space::S4)
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(strong(tile.title, ui).flex_1())
                    .child(muted(count.to_string(), ui)),
            );
        if tile.items.is_empty() {
            card = card.child(muted(tile.empty, ui));
        }
        for item in tile.items.into_iter().take(4) {
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S2)
                    .child(icon(tile.glyph, px(14.), ui.p.text_secondary))
                    .child(
                        div()
                            .truncate()
                            .type_step(text::BODY)
                            .text_color(ui.p.text_primary)
                            .child(item),
                    ),
            );
        }
        if listed > 4 {
            card = card.child(muted(format!("and {} more", listed - 4), ui));
        }
        row = row.child(card);
    }
    row
}
