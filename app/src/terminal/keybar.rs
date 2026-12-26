//! Thin `nsh` UI widgets for interactive control header, refusal banner, and
//! Mobile Key Bar (Pack 6). Pure helpers live in [`super::keybar_model`].

use nsh_base::{Terminal, TerminalApi};
use nsh_core::prelude::*;

use crate::net::control::{self, can_send_write};
use crate::net::live::Live;
use crate::terminal::input::{encode_key_bar, KeyBarAction, KeyBarOutput, StickyCtrl};
use crate::terminal::keybar_model::{
    control_status_label, format_control_banner, key_bar_colors, key_bar_specs, KeyBarSpec,
};
use crate::theme;

/// Top control bar showing lock state plus 1-tap Unlock Input / Lock action.
pub fn control_header(live: Live, pane_id: String, sticky: Signal<StickyCtrl>) -> impl IntoElement {
    let unlock_pane = pane_id.clone();
    let lock_pane = pane_id;
    view()
        .px_4()
        .py_2()
        .flex_row()
        .items_center()
        .justify_between()
        .border_b(px(1.0))
        .border_color(rgb(theme::LINE))
        .bg(rgb(theme::SURFACE))
        .child(status_pill(live))
        .child(
            view()
                .child(when(
                    move || !can_send_write(&live.control.get()),
                    move || unlock_button(live, unlock_pane.clone()),
                ))
                .child(when(
                    move || can_send_write(&live.control.get()),
                    move || lock_button(live, lock_pane.clone(), sticky),
                )),
        )
}

fn status_dot_color(live: Live) -> u32 {
    if can_send_write(&live.control.get()) {
        theme::TEAL
    } else {
        theme::DIM
    }
}

fn status_pill(live: Live) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            view()
                .w(px(8.0))
                .h(px(8.0))
                .rounded(px(4.0))
                .bg(move || rgb(status_dot_color(live))),
        )
        .child(
            text(move || control_status_label(&live.control.get()))
                .text_size(px(12.0))
                .text_color(rgb(theme::TEXT)),
        )
}

fn unlock_button(live: Live, pane: String) -> impl IntoElement {
    view()
        .px_3()
        .py_1()
        .rounded(px(6.0))
        .bg(rgb(theme::TEAL))
        .test_id("terminal-unlock-input")
        .on_press(move || control::attach_control(live, &pane))
        .child(
            text("Unlock Input")
                .text_size(px(12.0))
                .text_color(rgb(theme::TEXT)),
        )
}

fn lock_button(live: Live, pane: String, sticky: Signal<StickyCtrl>) -> impl IntoElement {
    view()
        .px_3()
        .py_1()
        .rounded(px(6.0))
        .bg(rgb(theme::GOLD))
        .test_id("terminal-lock-input")
        .on_press(move || {
            sticky.set(StickyCtrl::Off);
            control::detach_control(live, &pane);
        })
        .child(
            text("Lock")
                .text_size(px(12.0))
                .text_color(rgb(theme::GRAPHITE)),
        )
}

/// Reactive refusal banner; stays hidden unless `ControlState::Refused`.
pub fn refusal_banner(live: Live) -> impl IntoElement {
    when(
        move || format_control_banner(&live.control.get()).is_some(),
        move || {
            view()
                .px_4()
                .py_2()
                .border_b(px(1.0))
                .border_color(rgb(theme::GOLD))
                .bg(rgb(theme::SURFACE))
                .test_id("terminal-refusal-banner")
                .child(
                    text(move || format_control_banner(&live.control.get()).unwrap_or_default())
                        .text_size(px(12.0))
                        .text_color(rgb(theme::GOLD)),
                )
        },
    )
}

/// Horizontal scrollable Mobile Key Bar shown when interactive control is attached.
pub fn key_bar_row(
    live: Live,
    pane_id: String,
    sticky: Signal<StickyCtrl>,
    term_ref: ComponentRef<Terminal>,
) -> impl IntoElement {
    when(
        move || can_send_write(&live.control.get()),
        move || {
            let pane = pane_id.clone();
            scroll()
                .horizontal()
                .border_t(px(1.0))
                .border_color(rgb(theme::LINE))
                .bg(rgb(theme::SURFACE))
                .child(
                    view()
                        .px_3()
                        .py_2()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(each(
                            || key_bar_specs().to_vec(),
                            |spec: &KeyBarSpec| spec.test_id,
                            move |spec, _| {
                                key_button(
                                    live,
                                    pane.clone(),
                                    spec.get_untracked(),
                                    sticky,
                                    term_ref,
                                )
                            },
                        )),
                )
        },
    )
}

fn key_button(
    live: Live,
    pane: String,
    spec: KeyBarSpec,
    sticky: Signal<StickyCtrl>,
    term_ref: ComponentRef<Terminal>,
) -> impl IntoElement {
    view()
        .px_3()
        .py_2()
        .rounded(px(6.0))
        .test_id(spec.test_id)
        .bg(move || rgb(key_bar_colors(spec.kind, sticky.get()).0))
        .on_press(move || handle_key_press(live, &pane, spec.action, sticky, term_ref))
        .child(
            text(spec.label)
                .text_size(px(13.0))
                .text_color(move || rgb(key_bar_colors(spec.kind, sticky.get()).1)),
        )
}

fn dispatch_key_output(
    live: Live,
    pane: &str,
    output: KeyBarOutput,
    sticky: Signal<StickyCtrl>,
    clear_input: impl FnOnce(),
) {
    match output {
        KeyBarOutput::Bytes(bytes) => {
            control::send_input(live, pane, &bytes);
            clear_input();
        }
        KeyBarOutput::ToggleCtrl => sticky.update(StickyCtrl::toggle),
        KeyBarOutput::Scroll { direction, lines } => {
            control::send_scroll(live, pane, direction, lines);
        }
    }
}

fn handle_key_press(
    live: Live,
    pane: &str,
    action: KeyBarAction,
    sticky: Signal<StickyCtrl>,
    term_ref: ComponentRef<Terminal>,
) {
    if can_send_write(&live.control.get_untracked()) {
        dispatch_key_output(live, pane, encode_key_bar(action), sticky, || {
            clear_term_input(term_ref);
        });
    }
}

fn clear_term_input(term_ref: ComponentRef<Terminal>) {
    if let Some(api) = term_ref.api::<TerminalApi>() {
        api.clear_input();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use nsh_core::element::reactive::Runtime;

    use super::*;
    use crate::net::control::ControlState;
    use crate::net::live::{tests::test_hook, Link};
    use crate::net::pair::PairState;

    fn test_live() -> Live {
        Live {
            link: signal(Link::Open),
            snapshot: signal(None),
            inbox: signal(Vec::new()),
            error: signal(None),
            panes: signal(BTreeMap::new()),
            pairing: signal(PairState::Unpaired { reason: None }),
            grant_until: signal(None),
            control: signal(ControlState::Attached),
        }
    }

    #[test]
    fn dispatch_key_output_handles_bytes_toggle_and_scroll() {
        let rt = Runtime::default();
        let _guard = rt.enter();
        let _ = test_hook(Some(("w1:p1", 1)));
        let live = test_live();
        let sticky = signal(StickyCtrl::Off);
        let mut cleared = 0u32;
        dispatch_key_output(live, "w1:p1", KeyBarOutput::ToggleCtrl, sticky, || {});
        assert!(sticky.get_untracked().is_armed());
        dispatch_key_output(
            live,
            "w1:p1",
            encode_key_bar(KeyBarAction::CtrlC),
            sticky,
            || cleared += 1,
        );
        dispatch_key_output(
            live,
            "w1:p1",
            encode_key_bar(KeyBarAction::PageUp),
            sticky,
            || cleared += 1,
        );
        assert_eq!(cleared, 1);

        let sent = test_hook(None);
        assert!(sent.iter().any(|j| j.contains("\"type\":\"input\"")));
        assert!(sent.iter().any(|j| j.contains("\"type\":\"scroll\"")));
    }
}
