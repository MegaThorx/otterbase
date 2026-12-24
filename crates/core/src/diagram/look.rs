use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{Camera, Detail, Graph, Spots};
use crate::catalog::ObjectName;

/// How many colors a table can be given.
pub const COLORS: usize = 8;

/// What a user did to a diagram, and what is worth keeping of it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub detail: Detail,
    /// Tables have other sizes with each detail, and so other places.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    spots: BTreeMap<Detail, Places>,
    #[serde(with = "pairs", skip_serializing_if = "BTreeMap::is_empty")]
    pub colors: BTreeMap<ObjectName, usize>,
    /// `None` shows all of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<Camera>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
struct Places(#[serde(with = "pairs")] Spots);

impl Look {
    /// Where tables are with the current detail.
    pub fn spots(&self) -> &Spots {
        static NONE: Spots = Spots::new();
        self.spots
            .get(&self.detail)
            .map_or(&NONE, |places| &places.0)
    }

    pub fn spots_mut(&mut self) -> &mut Spots {
        &mut self.spots.entry(self.detail).or_default().0
    }

    /// Forgets where tables are, or only some of them.
    pub fn forget_spots(&mut self, tables: Option<&BTreeSet<ObjectName>>) {
        match tables {
            Some(tables) => self.spots_mut().retain(|table, _| !tables.contains(table)),
            None => self.spots_mut().clear(),
        }
    }

    /// Tables that have another name now keep what they had.
    pub fn carry_over(&mut self, old: &Graph, now: &Graph) {
        let mut taken = BTreeMap::new();
        for places in self.spots.values_mut() {
            taken.extend(old.renamed(now, &places.0));
        }
        for (old, new) in &taken {
            self.rename(old, new);
        }
    }

    /// A table has another name now and keeps what it had.
    pub fn rename(&mut self, old: &ObjectName, new: &ObjectName) {
        for places in self.spots.values_mut() {
            if let Some(spot) = places.0.remove(old) {
                places.0.insert(new.clone(), spot);
            }
        }
        if let Some(color) = self.colors.remove(old) {
            self.colors.insert(new.clone(), color);
        }
    }

    /// Drops everything about a table.
    pub fn forget(&mut self, table: &ObjectName) {
        for places in self.spots.values_mut() {
            places.0.remove(table);
        }
        self.colors.remove(table);
    }
}

/// JSON has only texts as keys, so maps are written as a list of pairs.
mod pairs {
    use super::*;

    pub fn serialize<K, V, S>(map: &BTreeMap<K, V>, to: S) -> Result<S::Ok, S::Error>
    where
        K: Serialize,
        V: Serialize,
        S: serde::Serializer,
    {
        to.collect_seq(map)
    }

    pub fn deserialize<'a, K, V, D>(from: D) -> Result<BTreeMap<K, V>, D::Error>
    where
        K: Deserialize<'a> + Ord,
        V: Deserialize<'a>,
        D: serde::Deserializer<'a>,
    {
        Ok(Vec::<(K, V)>::deserialize(from)?.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Contents, Point, graph::tests::catalog};
    use super::*;

    #[test]
    fn comes_back_as_it_was() {
        let table = ObjectName::new("s", "a \"b\"");
        let mut look = Look::default();
        look.spots_mut().insert(table.clone(), Point::new(1., -2.5));
        look.detail = Detail::Names;
        look.spots_mut().insert(table.clone(), Point::new(7., 8.));
        look.colors.insert(table, 3);
        let json = serde_json::to_value(&look).unwrap();
        assert_eq!(serde_json::from_value::<Look>(json).unwrap(), look);
        assert_eq!(
            serde_json::to_string(&Look::default()).unwrap(),
            r#"{"detail":"columns"}"#
        );
    }

    #[test]
    fn a_new_name_keeps_everything() {
        let graph = |name| Graph::read(&catalog(&[(name, &["id"])]), &Contents::schema("s"));
        let (old, new) = (ObjectName::new("s", "old"), ObjectName::new("s", "new"));
        let mut look = Look::default();
        look.spots_mut().insert(old.clone(), Point::new(7., 8.));
        look.colors.insert(old, 2);
        look.carry_over(&graph("old"), &graph("new"));
        assert_eq!(look.spots()[&new], Point::new(7., 8.));
        assert_eq!(look.colors[&new], 2);
    }
}
