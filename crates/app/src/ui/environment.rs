use gpui_kit::{App, Div, Hsla};
use otterbase_core::Environment;

use super::{ActiveLook as _, Tone, tag};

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
pub fn environment_tag(environment: Environment, cx: &App) -> Option<Div> {
    let tone = match environment {
        Environment::Unspecified => return None,
        Environment::Development | Environment::Test => Tone::Good,
        Environment::Staging => Tone::Warning,
        Environment::Production => Tone::Danger,
    };
    Some(tag(environment_name(environment), tone, cx))
}

/// The color that marks whatever works on this environment, where a mistake
/// would hurt.
pub fn environment_tint(environment: Environment, cx: &App) -> Option<Hsla> {
    match environment {
        Environment::Production => Some(cx.look().danger),
        Environment::Staging => Some(cx.look().warning),
        _ => None,
    }
}
