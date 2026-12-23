use gpui_kit::{
    component::{ActiveTheme as _, Sizable as _, tag::Tag},
    prelude::*,
    *,
};
use otterbase_core::Environment;

/// In the order they are offered.
pub const ENVIRONMENTS: [Environment; 5] = [
    Environment::Unspecified,
    Environment::Development,
    Environment::Test,
    Environment::Staging,
    Environment::Production,
];

pub fn environment_name(environment: Environment) -> &'static str {
    match environment {
        Environment::Unspecified => "Not set",
        Environment::Development => "Development",
        Environment::Test => "Test",
        Environment::Staging => "Staging",
        Environment::Production => "Production",
    }
}

/// Says where a connection leads. Nothing if the user didn't say.
pub fn environment_tag(environment: Environment) -> Option<Tag> {
    let tag = match environment {
        Environment::Unspecified => return None,
        Environment::Development | Environment::Test => Tag::secondary(),
        // The same in light and dark: the toolkit's own text on these colors
        // can't be read in the dark theme.
        Environment::Staging => solid(0xf59e0b, 0x1c1917),
        Environment::Production => solid(0xdc2626, 0xffffff),
    };
    let name = environment_name(environment);
    Some(tag.xsmall().flex_shrink_0().child(name))
}

fn solid(background: u32, text: u32) -> Tag {
    let background = rgb(background).into();
    Tag::custom(background, rgb(text).into(), background)
}

/// The color that marks whatever works on this environment, where a mistake
/// would hurt.
pub fn environment_tint(environment: Environment, cx: &App) -> Option<Hsla> {
    match environment {
        Environment::Production => Some(cx.theme().danger),
        Environment::Staging => Some(cx.theme().warning),
        _ => None,
    }
}
