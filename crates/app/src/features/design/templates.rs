//! What new objects start as.

use otterbase_core::{
    catalog::ObjectName,
    ddl::{DdlWriter, Features},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Template {
    View,
    MaterializedView,
    Function,
    Procedure,
    TriggerFunction,
    Trigger,
    Rule,
    Event,
}

impl Template {
    pub fn is_there(self, has: &Features) -> bool {
        match self {
            Self::View | Self::Trigger => true,
            Self::Function | Self::Procedure => has.routines,
            Self::MaterializedView => has.materialized_views,
            Self::TriggerFunction => has.trigger_functions,
            Self::Rule => has.rules,
            Self::Event => has.events,
        }
    }

    /// `table` is what a trigger or rule is for.
    pub fn text(self, ddl: &dyn DdlWriter, schema: &str, table: Option<&ObjectName>) -> String {
        let name = |name: &str| ddl.name(&ObjectName::new(schema, name));
        let target = table.map_or_else(|| name("table_name"), |table| ddl.name(table));
        // Where triggers have statements of their own, so do routines.
        let has_bodies = !ddl.features().trigger_functions;
        match self {
            Self::Function if has_bodies => format!(
                "CREATE FUNCTION {}(value INT)\nRETURNS INT\nDETERMINISTIC\nBEGIN\n    RETURN \
                 value + 1;\nEND;",
                name("new_function")
            ),
            Self::Procedure if has_bodies => format!(
                "CREATE PROCEDURE {}(IN value INT)\nBEGIN\n    SELECT value + 1 AS \
                 result;\nEND;",
                name("new_procedure")
            ),
            Self::Trigger if !ddl.features().routines => format!(
                "CREATE TRIGGER {}\nAFTER INSERT ON {target}\nBEGIN\n    SELECT new.rowid;\nEND;",
                name("new_trigger")
            ),
            Self::Trigger if has_bodies => format!(
                "CREATE TRIGGER {}\nBEFORE INSERT ON {target}\nFOR EACH ROW\nBEGIN\n    SET \
                 @inserted = 1;\nEND;",
                name("new_trigger")
            ),
            Self::Event => format!(
                "CREATE EVENT {}\nON SCHEDULE EVERY 1 DAY\nDISABLE\nDO\nBEGIN\n    SET @started = \
                 NOW();\nEND;",
                name("new_event")
            ),
            Self::View => format!("CREATE VIEW {} AS\nSELECT 1 AS id;", name("new_view")),
            Self::MaterializedView => format!(
                "CREATE MATERIALIZED VIEW {} AS\nSELECT 1 AS id;",
                name("new_view")
            ),
            Self::Function => format!(
                "CREATE FUNCTION {}(value integer)\nRETURNS integer\nLANGUAGE plpgsql\nSTABLE\nAS \
                 $$\nBEGIN\n    RETURN value + 1;\nEND;\n$$;",
                name("new_function")
            ),
            Self::Procedure => format!(
                "CREATE PROCEDURE {}(value integer)\nLANGUAGE plpgsql\nAS $$\nBEGIN\n    RAISE \
                 NOTICE 'Called with %', value;\nEND;\n$$;",
                name("new_procedure")
            ),
            Self::TriggerFunction => format!(
                "CREATE FUNCTION {}()\nRETURNS trigger\nLANGUAGE plpgsql\nAS $$\nBEGIN\n    \
                 RETURN NEW;\nEND;\n$$;",
                name("new_trigger_function")
            ),
            Self::Trigger => format!(
                "CREATE TRIGGER new_trigger\nBEFORE INSERT OR UPDATE ON {target}\nFOR EACH \
                 ROW\nEXECUTE FUNCTION {}();",
                name("new_trigger_function")
            ),
            Self::Rule => {
                format!("CREATE RULE new_rule AS\nON DELETE TO {target}\nDO INSTEAD NOTHING;")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use otterbase_core::{ddl::save_text, driver};

    use super::*;

    #[test]
    fn all_can_be_saved() {
        for id in ["postgres", "mysql"] {
            let dialect = driver::by_id(id).unwrap().dialect();
            let ddl = dialect.ddl().unwrap();
            for template in [
                Template::View,
                Template::MaterializedView,
                Template::Function,
                Template::Procedure,
                Template::TriggerFunction,
                Template::Trigger,
                Template::Rule,
                Template::Event,
            ] {
                if !template.is_there(&ddl.features()) {
                    continue;
                }
                let table = ObjectName::new("My shop", "orders");
                let text = template.text(ddl, "My shop", Some(&table));
                let saved = save_text(dialect, ddl, None, &text, &Default::default()).unwrap();
                assert_eq!(saved.object.name.schema, "My shop", "{text}");
            }
        }
    }
}
