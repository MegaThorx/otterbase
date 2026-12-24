//! What new objects start as.

use otterbase_core::{catalog::ObjectName, ddl::DdlWriter};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Template {
    View,
    MaterializedView,
    Function,
    Procedure,
    TriggerFunction,
    Trigger,
    Rule,
}

impl Template {
    /// `table` is what a trigger or rule is for.
    pub fn text(self, ddl: &dyn DdlWriter, schema: &str, table: Option<&ObjectName>) -> String {
        let name = |name: &str| ddl.name(&ObjectName::new(schema, name));
        let target = table.map_or_else(|| name("table_name"), |table| ddl.name(table));
        match self {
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
        let dialect = driver::by_id("postgres").unwrap().dialect();
        let ddl = dialect.ddl().unwrap();
        for template in [
            Template::View,
            Template::MaterializedView,
            Template::Function,
            Template::Procedure,
            Template::TriggerFunction,
            Template::Trigger,
            Template::Rule,
        ] {
            let table = ObjectName::new("My shop", "orders");
            let text = template.text(ddl, "My shop", Some(&table));
            let saved = save_text(dialect, ddl, None, &text, &Default::default()).unwrap();
            assert_eq!(saved.object.name.schema, "My shop", "{text}");
        }
    }
}
