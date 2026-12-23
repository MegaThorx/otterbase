//! Shows running jobs in the status bar.

use gpui_kit::{
    AnyElement, App, Window,
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        progress::Progress,
        spinner::Spinner,
    },
    prelude::*,
    *,
};

use crate::{
    registry::{Registry, Side, StatusItem},
    state::State,
};

pub fn register(registry: &mut Registry) {
    registry.status(StatusItem {
        id: "jobs",
        side: Side::Right,
        render: status,
    });
}

/// The newest job, and how many more there are.
fn status(_: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let jobs = &State::global(cx).jobs;
    let running = jobs.read(cx).running();
    let job = running.last()?;
    let mut text = match job.detail.is_empty() {
        true => job.title.to_string(),
        false => format!("{} · {}", job.title, job.detail),
    };
    if running.len() > 1 {
        text.push_str(&format!(" (+{})", running.len() - 1));
    }
    let (id, jobs) = (job.id, jobs.clone());
    let progress = job.progress.map(|done| {
        Progress::new("job-progress")
            .w(px(80.))
            .value(done.clamp(0., 1.) * 100.)
    });
    let row = h_flex()
        .gap_2()
        .child(Spinner::new().xsmall())
        .child(div().truncate().child(text))
        .children(progress)
        .child(
            Button::new("cancel-job")
                .label("Stop")
                .xsmall()
                .ghost()
                .on_click(move |_, _, cx| jobs.update(cx, |jobs, cx| jobs.cancel(id, cx))),
        );
    Some(row.into_any_element())
}
