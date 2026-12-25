//! Shows running jobs in the status bar.

use gpui_kit::{
    AnyElement, App, Window,
    component::{Sizable as _, h_flex, progress::Progress, spinner::Spinner},
    prelude::*,
    *,
};

use crate::{
    registry::{Registry, Side, StatusItem},
    state::State,
    ui::{self, size},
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
            .w(size(80.))
            .value(done.clamp(0., 1.) * 100.)
    });
    let row = h_flex()
        .gap(size(8.))
        .child(Spinner::new().xsmall())
        .child(div().truncate().child(text))
        .children(progress)
        .child(
            ui::ghost_button("cancel-job", "Stop")
                .h(size(22.))
                .px(size(8.))
                .on_click(move |_, _, cx| jobs.update(cx, |jobs, cx| jobs.cancel(id, cx))),
        );
    Some(row.into_any_element())
}
