//! The same features on MySQL and MariaDB, against the servers in
//! OTTERBASE_TEST_MYSQL_URL and OTTERBASE_TEST_MARIADB_URL.

use super::*;
use crate::features::design::table::Page;

const SERVERS: [&str; 2] = ["OTTERBASE_TEST_MYSQL_URL", "OTTERBASE_TEST_MARIADB_URL"];

impl Setup {
    /// `sql` prepares the database, which it calls `$s`.
    fn on(variable: &str, name: &str, sql: &str, cx: &mut TestAppContext) -> Option<Self> {
        let Ok(url) = std::env::var(variable) else {
            eprintln!("skipped: {variable} is not set");
            return None;
        };
        let profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
        let mut this = Self::connect(profile, name, cx);
        this.sql(&format!(
            "drop database if exists $s; create database $s; {sql}"
        ));
        // Which server it is decides what there is to choose from.
        let id = this.id;
        this.app
            .wait(|_, cx| State::global(cx).catalogs.read(cx).catalog(id).is_some());
        Some(this)
    }

    fn is_maria(&self) -> bool {
        self.session.server().version.contains("MariaDB")
    }

    fn gone(self) {
        self.sql("drop database $s");
    }

    fn change(&mut self, tab: &Entity<TableDesigner>, act: impl FnOnce(&mut table::TestModel)) {
        self.app.update(|window, cx| {
            let form = tab.read(cx).form.clone().unwrap();
            form.update(cx, |form, cx| form.change("rows", window, cx, act));
        });
    }

    /// The fields one sees on a page.
    fn fields(&mut self, tab: &Entity<TableDesigner>, page: Page) -> Vec<String> {
        self.change(tab, |model| {
            model.page = page;
            model.selected = 0;
        });
        self.app.update(|_, cx| {
            let form = tab.read(cx).form.clone().unwrap();
            let fields = form.read(cx).fields();
            fields.iter().map(|field| field.id.to_string()).collect()
        })
    }

    /// Types into a field of the page that is open.
    fn type_into(&mut self, tab: &Entity<TableDesigner>, field: &str, text: &str) {
        self.app.update(|window, cx| {
            let form = tab.read(cx).form.clone().unwrap();
            form.update(cx, |form, cx| form.focus(field, window, cx));
        });
        self.app.input(text);
    }

    /// Saves, and agrees if it is asked.
    fn save(&mut self, tab: &Entity<TableDesigner>) {
        // An older failure says nothing about this.
        self.app.update(|_, cx| {
            let runner = tab.read(cx).runner.clone();
            runner.update(cx, |runner, cx| runner.clear(cx));
        });
        self.app
            .update(|window, cx| eprintln!("FOCUS {:?}", window.focused(cx).is_some()));
        // A dialog that has just closed gives the focus back a little later.
        self.app.wait(|window, cx| window.focused(cx).is_some());
        self.app.press("secondary-s");
        let mut asks = false;
        self.app.wait_or(
            |window, cx| {
                asks = window.has_active_dialog(cx);
                let runner = tab.read(cx).runner.read(cx);
                asks || !tab.read(cx).is_changed || runner.error().is_some()
            },
            |_, cx| tab.read(cx).doing(cx),
        );
        if asks {
            self.agree();
        }
        self.app.wait_or(
            |_, cx| {
                let runner = tab.read(cx).runner.read(cx);
                !tab.read(cx).is_changed || runner.error().is_some()
            },
            |_, cx| tab.read(cx).doing(cx),
        );
    }

    fn error(&mut self, tab: &Entity<TableDesigner>) -> Option<String> {
        self.app.update(|_, cx| {
            let runner = tab.read(cx).runner.read(cx);
            runner.error().map(ToString::to_string)
        })
    }
}

fn a_table_is_designed(variable: &str, cx: &mut TestAppContext) {
    let sql = "create table $s.book (id int primary key auto_increment, title varchar(40), \
               note json, stock int, constraint enough check (stock > 0)); \
               insert into $s.book (title, stock) values ('Otters', 3); \
               create view $s.titles as select title from $s.book";
    let Some(mut setup) = Setup::on(variable, "table", sql, cx) else {
        return;
    };
    let tab = setup.design("book");
    let is_maria = setup.is_maria();

    // Nothing is offered that isn't there.
    let pages = setup.app.update(|_, cx| {
        let form = tab.read(cx).form.clone().unwrap();
        Page::all(&form.read(cx).model.has())
    });
    assert!(!pages.contains(&Page::Policies) && !pages.contains(&Page::Keys));
    let fields = setup.fields(&tab, Page::Table);
    for id in ["table engine", "table collation", "table partitions"] {
        assert!(fields.iter().any(|field| field == id), "{fields:?}");
    }
    assert!(!fields.iter().any(|field| field == "table owner"));
    let fields = setup.fields(&tab, Page::Checks);
    let is_switched = fields
        .iter()
        .any(|field| field.starts_with("check enforced"));
    assert_eq!(is_switched, !is_maria);

    // All of it in one statement, besides the view.
    setup.fields(&tab, Page::Columns);
    setup.fill(&tab, "name title", "heading");
    setup.change(&tab, |model| {
        let stock = model.design.names.iter().position(|name| name == "stock");
        let ddl = model.ddl;
        assert!(model.design.move_column(ddl, stock.unwrap(), 1));
        let comment = Some("It's `what` one sells".to_owned());
        model.design.table.comment = comment;
        model.add(Page::Indexes);
        let index = model.design.table.indexes.last_mut().unwrap();
        index.name = "by heading".into();
        model.page = Page::Indexes;
    });
    let index = setup.app.update(|_, cx| {
        let form = tab.read(cx).form.clone().unwrap();
        let table = &form.read(cx).model.design.table;
        table.indexes.len() - 1
    });
    setup.type_into(&tab, &format!("index keys {index}"), "heading(5), id DESC");
    let plan = setup.plan(&tab, "by heading");
    assert_eq!(plan.matches("ALTER TABLE").count(), 1, "{plan}");
    assert!(plan.contains("(`heading`(5), `id` DESC)"), "{plan}");
    assert!(plan.contains("AFTER `id`"), "{plan}");
    setup.save(&tab);
    assert_eq!(setup.error(&tab), None);
    let row = setup.sql("select concat(id, heading, stock) from $s.book");
    assert_eq!(row.as_deref(), Some("1Otters3"));
    let row = setup.sql("select title from $s.titles");
    assert_eq!(row.as_deref(), Some("Otters"));
    let places = "select group_concat(column_name order by ordinal_position) \
                  from information_schema.columns \
                  where table_schema = '$s' and table_name = 'book'";
    assert_eq!(setup.sql(places).as_deref(), Some("id,stock,heading,note"));

    // What was saved is what is there.
    setup.wait_for(&tab, |tab, cx| !tab.is_locked(cx));
    let is_same = setup.app.update(|_, cx| {
        let form = tab.read(cx).form.clone().unwrap();
        let design = &form.read(cx).model.design;
        !design.is_changed() && design.names.iter().any(|name| name == "heading")
    });
    assert!(is_same);
    setup.gone();
}

fn a_failure_shows_what_is_done(variable: &str, cx: &mut TestAppContext) {
    let sql = "create table $s.maker (id int primary key); \
               create table $s.book (id int primary key, maker int, title varchar(9), \
               constraint made foreign key (maker) references $s.maker (id)); \
               insert into $s.book values (1, null, 'x'), (2, null, 'x')";
    let Some(mut setup) = Setup::on(variable, "halfway", sql, cx) else {
        return;
    };
    let tab = setup.design("book");
    // The key has to go before it can come back, and between that, the values
    // are in the way.
    setup.change(&tab, |model| {
        let key = &mut model.design.table.foreign_keys[0];
        key.on_delete = otterbase_core::catalog::ForeignKeyAction::Cascade;
        model.page = Page::Indexes;
        model.add(Page::Indexes);
        let index = model.design.table.indexes.last_mut().unwrap();
        index.name = "one".into();
        index.unique = true;
    });
    let index = setup.app.update(|_, cx| {
        let form = tab.read(cx).form.clone().unwrap();
        let table = &form.read(cx).model.design.table;
        table.indexes.len() - 1
    });
    setup.type_into(&tab, &format!("index keys {index}"), "title");
    let plan = setup.plan(&tab, "one");
    assert!(plan.matches("ALTER TABLE").count() > 1, "{plan}");
    setup.app.update(|_, cx| {
        let pane = tab.read(cx).pane.read(cx);
        let first = pane.notices().into_iter().next().unwrap();
        assert!(first.starts_with("Each step is final"), "{first}");
    });
    setup.save(&tab);
    let error = setup.error(&tab).unwrap();
    assert!(error.contains("This is done and stays:"), "{error}");
    assert!(error.contains("DROP FOREIGN KEY"), "{error}");
    assert!(error.contains("The rest was not changed."), "{error}");
    // The designer goes on from what is there now.
    setup.app.wait(|_, cx| {
        let plan = tab.read(cx).pane.read(cx).plan.clone();
        let sql = plan.map(|plan| plan.to_string()).unwrap_or_default();
        sql.contains("`one`") && !sql.contains("DROP FOREIGN KEY")
    });
    setup.sql("delete from $s.book where id = 2");
    setup.save(&tab);
    assert_eq!(setup.error(&tab), None);
    let rule = "select delete_rule from information_schema.referential_constraints \
                where constraint_schema = '$s'";
    assert_eq!(setup.sql(rule).as_deref(), Some("CASCADE"));
    setup.gone();
}

fn definitions_are_edited(variable: &str, cx: &mut TestAppContext) {
    let sql = "create table $s.book (id int primary key, title varchar(40)); \
               create procedure $s.twice(n int) comment 'Doubles' select n * 2; \
               create trigger $s.shout before insert on $s.book for each row \
               set new.title = upper(new.title); \
               create event $s.nightly on schedule every 1 day disable comment 'Rests' \
               do set @a = 1";
    let Some(mut setup) = Setup::on(variable, "text", sql, cx) else {
        return;
    };
    let save = |setup: &mut Setup, tab: &Entity<DefinitionEditor>| {
        setup.app.press("secondary-s");
        let mut asks = false;
        setup.app.wait(|window, cx| {
            asks = window.has_active_dialog(cx);
            asks || !tab.read(cx).is_changed
        });
        if asks {
            setup.agree();
        }
        setup.app.wait(|_, cx| !tab.read(cx).is_changed);
    };
    let procedure = ObjectKind::Routine(RoutineKind::Procedure);
    let object = ObjectRef::new(procedure, setup.name("twice")).with_detail("int");
    let object = match setup.is_maria() {
        true => object.with_detail("int(11)"),
        false => object,
    };
    let tab = setup.definition_of(object);
    let text = setup.app.update(|_, cx| value(&tab, cx));
    assert!(text.contains("COMMENT 'Doubles'"), "{text}");
    // Several statements need no help here.
    let text = text.replace("select n * 2", "begin set @n = n; select @n * 4; end");
    setup.write(&tab, &text);
    save(&mut setup, &tab);
    assert_eq!(setup.sql("call $s.twice(2)").as_deref(), Some("8"));
    let comment = "select routine_comment from information_schema.routines \
                   where routine_schema = '$s'";
    assert_eq!(setup.sql(comment).as_deref(), Some("Doubles"));

    let trigger = ObjectRef::new(ObjectKind::Trigger, setup.name("book")).with_detail("shout");
    let tab = setup.definition_of(trigger);
    let text = setup.app.update(|_, cx| value(&tab, cx));
    setup.write(&tab, &text.replace("upper", "lower"));
    save(&mut setup, &tab);
    setup.sql("insert into $s.book values (1, 'Otters')");
    let title = setup.sql("select title from $s.book");
    assert_eq!(title.as_deref(), Some("otters"));

    let tab = setup.definition(ObjectKind::Event, "nightly");
    let text = setup.app.update(|_, cx| value(&tab, cx));
    setup.write(&tab, &text.replace("1 DAY", "2 DAY"));
    save(&mut setup, &tab);
    let event = "select concat(interval_value, status, event_comment) \
                 from information_schema.events where event_schema = '$s'";
    assert_eq!(setup.sql(event).as_deref(), Some("2DISABLEDRests"));

    // Each of the new ones can be saved as it is.
    let (id, schema) = (setup.id, setup.schema.clone());
    for template in [
        Template::View,
        Template::Function,
        Template::Procedure,
        Template::Trigger,
        Template::Event,
    ] {
        let table = setup.name("book");
        let tab = setup.app.update(|window, cx| {
            text::create(id, template, &schema, Some(&table), window, cx).unwrap()
        });
        setup.app.wait(|_, cx| !value(&tab, cx).is_empty());
        // MySQL only lets some users make functions while it logs changes.
        save(&mut setup, &tab);
        // The server writes the types in another way.
        setup.app.wait(|_, cx| tab.read(cx).baseline.is_some());
    }
    setup.gone();
}

/// What can be done with everything in the tree.
fn only_offers_what_is_there(variable: &str, cx: &mut TestAppContext) {
    let sql = "create table $s.t (id int)";
    let Some(mut setup) = Setup::on(variable, "offers", sql, cx) else {
        return;
    };
    let (id, is_maria) = (setup.id, setup.is_maria());
    let object = |kind| TreeNode::Object {
        connection: id,
        object: ObjectRef::new(kind, setup.name("t")),
    };
    let relation = ObjectKind::Relation;
    let nodes = [
        TreeNode::Connection(id),
        object(ObjectKind::Schema),
        object(TABLE),
        object(relation(RelationKind::PartitionedTable)),
        object(relation(RelationKind::View)),
        object(ObjectKind::Routine(RoutineKind::Function)),
        object(ObjectKind::Event),
        object(ObjectKind::Sequence),
    ];
    let offered = setup.app.update(|_, cx| {
        let mut registry = Registry::default();
        super::super::actions::register(&mut registry);
        nodes.map(|node| {
            let all = registry.tree_actions.iter();
            let all = all.filter(|action| (action.applies)(&node, cx));
            all.map(|action| action.title.to_string())
                .collect::<Vec<_>>()
        })
    });
    let has = |ix: usize, title: &str| offered[ix].iter().any(|other| other == title);
    assert!(has(0, "New schema…"), "{offered:?}");
    assert!(
        has(2, "Design table") && has(3, "Design table"),
        "{offered:?}"
    );
    assert!(has(2, "New trigger"), "{offered:?}");
    assert!(has(2, "Comment…") && has(5, "Comment…") && has(6, "Comment…"));
    // A view has none there, and a schema only on one of them.
    assert!(!has(4, "Comment…") && !has(4, "New trigger"));
    assert_eq!(has(1, "Comment…"), is_maria);
    assert!(has(1, "Drop…") && !has(1, "Rename…"), "{offered:?}");
    for (ix, titles) in offered.iter().enumerate() {
        for word in [
            "database",
            "extension",
            "rule",
            "artition",
            "owner",
            "olicy",
            "aterialized",
        ] {
            let mut titles = titles.iter();
            assert!(!titles.any(|title| title.contains(word)), "{word}: {ix}");
        }
    }
    // Here, the dialog knows no owner.
    setup.app.update(|window, cx| {
        objects::new_schema(id, window, cx);
        assert!(window.has_active_dialog(cx));
        window.close_dialog(cx);
    });
    setup.gone();
}

macro_rules! on_both {
    ($($name:ident, $mysql:ident, $mariadb:ident;)*) => {$(
        #[gpui_kit::test]
        fn $mysql(cx: &mut TestAppContext) {
            $name(SERVERS[0], cx);
        }

        #[gpui_kit::test]
        fn $mariadb(cx: &mut TestAppContext) {
            $name(SERVERS[1], cx);
        }
    )*};
}

on_both! {
    a_table_is_designed, a_table_on_mysql, a_table_on_mariadb;
    a_failure_shows_what_is_done, a_failure_on_mysql, a_failure_on_mariadb;
    definitions_are_edited, definitions_on_mysql, definitions_on_mariadb;
    only_offers_what_is_there, offers_on_mysql, offers_on_mariadb;
}
