//! Shows notices in a corner of the window, and lists the latest ones.

use std::{cell::Cell, rc::Rc, time::Duration};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        button::ButtonVariants as _,
        h_flex,
        notification::{Notification, NotificationType},
        v_flex,
    },
    prelude::*,
    *,
};
use uuid::Uuid;

use crate::{
    registry::{Command, Menu, Place, Registry, Side, StatusItem},
    state::{
        State,
        notices::{Level, Notice},
    },
    ui,
};

/// An error takes longer to read than the usual few seconds.
const ERROR_STAYS: Duration = Duration::from_secs(15);
const TICK: Duration = Duration::from_millis(500);

pub(super) fn register(registry: &mut Registry) {
    registry.command(
        Command::new("notices.show", "Recent notices", list)
            .menu(Menu::View, "2 panels")
            .place(Place::new("After a notice", |cx| {
                State::global(cx).notices.read(cx).recent().next().is_some()
            })),
    );
    registry.status(StatusItem {
        id: "notices",
        side: Side::Right,
        render: status,
    });
}

/// The errors that are on show.
#[derive(Default)]
struct Cards {
    all: Vec<Card>,
    next: usize,
}

impl Global for Cards {}

struct Card {
    id: usize,
    trouble_of: Option<Uuid>,
    /// Where it was last drawn.
    bounds: Rc<Cell<Bounds<Pixels>>>,
}

pub(super) fn show(notice: &Notice, window: &mut Window, cx: &mut App) {
    let kind = match notice.level {
        Level::Info => NotificationType::Info,
        Level::Error => NotificationType::Error,
    };
    let card = Notification::new()
        .with_type(kind)
        .title(notice.title.clone())
        // An empty one would still take up a line.
        .when(!notice.message.is_empty(), |it| {
            it.message(notice.message.clone())
        });
    if notice.level == Level::Info {
        return window.push_notification(card, cx);
    }
    let cards = cx.default_global::<Cards>();
    cards.next += 1;
    let id = cards.next;
    let bounds = Rc::new(Cell::new(Bounds::default()));
    cards.all.push(Card {
        id,
        trouble_of: notice.trouble_of,
        bounds: bounds.clone(),
    });
    let card = card
        .id1::<Card>(id)
        .autohide(false)
        .content(move |_, _, _| measure(bounds.clone()).into_any_element())
        .on_close(move |_, cx| {
            cx.global_mut::<Cards>().all.retain(|card| card.id != id);
        });
    let card = card.when_some(notice.again.clone(), |card, again| {
        card.action(move |_, _, cx| {
            let again = again.clone();
            ui::button("again")
                .label("Try again…")
                .on_click(cx.listener(move |card, _, window, cx| {
                    card.dismiss(window, cx);
                    let again = again.clone();
                    window.defer(cx, move |window, cx| again(window, cx));
                }))
        })
    });
    window.push_notification(card, cx);
    // The toolkit hides them all after the same few seconds.
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let mut left = ERROR_STAYS;
        while !left.is_zero() {
            cx.background_executor().timer(TICK).await;
            let read = handle.update(cx, |_, window, cx| is_read(window, cx));
            match read {
                Ok(true) => {}
                Ok(false) => left = left.saturating_sub(TICK),
                Err(_) => return,
            }
        }
        let _ = handle.update(cx, |_, window, cx| {
            window.remove_notification1::<Card>(id, cx);
        });
    })
    .detach();
}

/// Takes no room, but notes where the text of a card is.
fn measure(bounds: Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement {
    canvas(move |at, _, _| bounds.set(at), |_, _, _, _| {})
        .absolute()
        .inset_0()
}

/// Whether the pointer is on one of the cards. They lie on top of each other,
/// so none goes while one is read.
fn is_read(window: &Window, cx: &App) -> bool {
    // What is around the text: the space above and below. To the sides, all
    // cards are as wide as each other.
    const PADDING: Pixels = px(14.);
    let settings = &cx.theme().notification;
    let right = window.viewport_size().width - settings.margins.right;
    let pointer = window.mouse_position();
    let is_beside = pointer.x < right - settings.width || pointer.x > right;
    let mut cards = cx.global::<Cards>().all.iter();
    // The pointer of a test or of the driver is never said to be in the window.
    let is_here = window.is_window_hovered() || cfg!(any(test, feature = "driver"));
    is_here
        && !is_beside
        && cards.any(|card| {
            let at = card.bounds.get();
            (at.top() - PADDING..=at.bottom() + PADDING).contains(&pointer.y)
        })
}

/// What was wrong with this connection or transfer is over.
pub(super) fn end_trouble(of: Uuid, window: &mut Window, cx: &mut App) {
    let cards = &cx.default_global::<Cards>().all;
    let over = cards.iter().filter(|card| card.trouble_of == Some(of));
    for id in over.map(|card| card.id).collect::<Vec<_>>() {
        window.remove_notification1::<Card>(id, cx);
    }
}

fn status(_: &mut Window, cx: &mut App) -> Option<AnyElement> {
    State::global(cx).notices.read(cx).recent().next()?;
    let button = ui::button("notices")
        .xsmall()
        .ghost()
        .icon(IconName::Bell)
        .accessibility_label("Recent notices")
        .tooltip("Recent notices")
        .on_click(|_, window, cx| list(window, cx));
    Some(button.into_any_element())
}

/// Everything that was said lately, as the cards go by themselves.
fn list(window: &mut Window, cx: &mut App) {
    let notices: Vec<_> = {
        let notices = State::global(cx).notices.read(cx);
        notices.recent().cloned().collect()
    };
    window.open_dialog(cx, move |dialog, _, cx| {
        let rows = notices.iter().enumerate();
        let rows: Vec<_> = rows.map(|(ix, notice)| row(ix, notice, cx)).collect();
        dialog.title("Recent notices").w(px(620.)).child(
            v_flex()
                .id("notices")
                .max_h(px(460.))
                .overflow_y_scroll()
                .gap_3()
                .children(rows),
        )
    });
}

fn row(ix: usize, notice: &Notice, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let (icon, color) = match notice.level {
        Level::Info => (IconName::Info, theme.info),
        Level::Error => (IconName::CircleX, theme.danger),
    };
    let text = format!("{}\n{}", notice.title, notice.message);
    h_flex()
        .items_start()
        .gap_2()
        .text_sm()
        .child(Icon::new(icon).small().mt_0p5().text_color(color))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(notice.title.clone()),
                )
                .when(!notice.message.is_empty(), |it| {
                    it.child(notice.message.clone())
                }),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_xs()
                .mt_0p5()
                .text_color(theme.muted_foreground)
                .child(ui::moment(notice.at)),
        )
        .child(ui::copy_button(("copy-notice", ix), text.trim_end().into()))
}
