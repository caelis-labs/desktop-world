//! Pure X11 ↔ AT-SPI comparison. Ownership, visibility, bus credentials and
//! tree membership are checked by the native reader before admitting a pair.
//! Do not promote a read-only binding when its sibling later disappears.

type Rect = [i32; 4];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Client {
    pub owner: (u32, u64),
    pub window: (u32, u64),
    pub frame: u32,
    pub title: String,
    pub bounds: Rect,
    pub frame_bounds: Rect,
}

/// Baseline from the successful X11 list that supplied the public window
/// references and titles. A fresh, internally consistent pair is insufficient
/// if the two windows switched documents since that list.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Inventory {
    Single(u32),
    Pair(Box<[Client; 2]>),
}

impl Inventory {
    pub(crate) fn listed(owned: &[u32], clients: Vec<Client>) -> Option<Self> {
        match owned {
            [id] if clients.is_empty() => Some(Self::Single(*id)),
            [a, b] if a != b => {
                let [first, second]: [Client; 2] = clients.try_into().ok()?;
                let owner = first.owner;
                if first.window.0 != *a
                    || second.window.0 != *b
                    || !first.usable(owner)
                    || !second.usable(owner)
                {
                    return None;
                }
                Some(Self::Pair(Box::new([first, second])))
            }
            _ => None,
        }
    }

    pub(crate) fn present_in(&self, ids: &[u32]) -> bool {
        match self {
            Self::Single(id) => ids.contains(id),
            Self::Pair(rows) => rows.iter().all(|row| ids.contains(&row.window.0)),
        }
    }

    pub(crate) fn same_members(&self, owned: &[u32]) -> bool {
        let count = match self {
            Self::Single(_) => 1,
            Self::Pair(_) => 2,
        };
        owned.len() == count && self.present_in(owned)
    }

    pub(crate) fn contains_client(&self, current: &Client) -> bool {
        matches!(self, Self::Pair(rows) if rows.contains(current))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AccessibleWindow<N> {
    pub node: N,
    pub title: String,
    pub bounds: Rect,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Binding<N> {
    Single(N),
    Pair {
        application: N,
        selected: usize,
        // Retain both matches, sorted by XID. A different sibling, bus name,
        // decoration, title or geometry invalidates the whole observation.
        entries: Box<[(Client, AccessibleWindow<N>); 2]>,
    },
}

impl Client {
    fn usable(&self, owner: (u32, u64)) -> bool {
        self.owner == owner
            && owner.0 != 0
            && self.window.0 != 0
            && self.window.1 != 0
            && self.frame != 0
            && !self.title.trim().is_empty()
            && self.title.chars().count() <= 80
            && !self.title.chars().any(char::is_control)
            && (0..2).all(|axis| {
                let client = self.bounds;
                let outer = self.frame_bounds;
                client[axis + 2] > 0
                    && outer[axis + 2] > 0
                    && client[axis] >= outer[axis]
                    && i64::from(client[axis]) + i64::from(client[axis + 2])
                        <= i64::from(outer[axis]) + i64::from(outer[axis + 2])
            })
    }

    fn occupies(&self, bounds: Rect) -> bool {
        self.bounds == bounds || self.frame_bounds == bounds
    }
}

impl<N: Eq> Binding<N> {
    pub(crate) fn pair(
        application: N,
        owner: (u32, u64),
        requested: (u32, u64),
        clients: Vec<Client>,
        roots: Vec<AccessibleWindow<N>>,
    ) -> Option<Self> {
        let mut clients: [Client; 2] = clients.try_into().ok()?;
        let mut roots: [AccessibleWindow<N>; 2] = roots.try_into().ok()?;
        clients.sort_by_key(|c| c.window.0);
        let [a, b] = &clients;
        if !a.usable(owner)
            || !b.usable(owner)
            || a.window.0 == b.window.0
            || a.frame == b.frame
            || a.frame == b.window.0
            || b.frame == a.window.0
            || a.title.to_lowercase() == b.title.to_lowercase()
            || a.occupies(b.bounds)
            || a.occupies(b.frame_bounds)
            || roots[0].node == roots[1].node
            || roots.iter().any(|root| root.node == application)
        {
            return None;
        }
        let selected = clients.iter().position(|c| c.window == requested)?;
        if roots[1].title == a.title {
            roots.swap(0, 1);
        }
        // Each independent discriminator must select the same unique peer.
        if clients
            .iter()
            .zip(&roots)
            .any(|(client, root)| client.title != root.title || !client.occupies(root.bounds))
        {
            return None;
        }
        let [first, second] = clients;
        let [one, two] = roots;
        Some(Self::Pair {
            application,
            selected,
            entries: Box::new([(first, one), (second, two)]),
        })
    }

    pub(crate) fn root(&self) -> &N {
        match self {
            Self::Single(node) => node,
            Self::Pair {
                selected, entries, ..
            } => &entries[*selected].1.node,
        }
    }

    pub(crate) fn single_window(&self) -> bool {
        matches!(self, Self::Single(_))
    }

    pub(crate) fn still_listed(&self, listed: Option<&Inventory>, target: u64) -> bool {
        match (self, listed) {
            (Self::Single(_), Some(Inventory::Single(id))) => u64::from(*id) == target,
            (
                Self::Pair {
                    entries, selected, ..
                },
                Some(list),
            ) => {
                u64::from(entries[*selected].0.window.0) == target
                    && entries
                        .iter()
                        .all(|(client, _)| list.contains_client(client))
            }
            _ => false,
        }
    }

    pub(crate) fn accepts_child(&self, node: &N, expected_parent: &N, parent: &N) -> bool {
        match self {
            Self::Single(_) => true,
            Self::Pair {
                application,
                entries,
                ..
            } => {
                parent == expected_parent
                    && node != application
                    && entries.iter().all(|(_, root)| &root.node != node)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: (u32, u64) = (78, 913);
    const TARGET: (u32, u64) = (17, 910);
    const APP: &str = ":1.54/root";
    type Roots = Vec<AccessibleWindow<&'static str>>;

    fn inventory() -> (Vec<Client>, Roots) {
        let clients = [(17, 910, "Ledger", -600), (42, 980, "Archive", 40)]
            .into_iter()
            .map(|(window, generation, title, x)| Client {
                owner: OWNER,
                window: (window, generation),
                frame: window + 100,
                title: title.into(),
                bounds: [x, 60, 480, 270],
                frame_bounds: [x - 4, 36, 488, 298],
            })
            .collect();
        let roots = vec![
            AccessibleWindow {
                node: ":1.54/b",
                title: "Archive".into(),
                bounds: [36, 36, 488, 298],
            },
            AccessibleWindow {
                node: ":1.54/a",
                title: "Ledger".into(),
                bounds: [-600, 60, 480, 270],
            },
        ];
        (clients, roots)
    }

    #[test]
    fn internally_consistent_pair_must_match_both_windows_from_the_original_list() {
        let baseline = Inventory::listed(&[17, 42], inventory().0).unwrap();
        assert!(baseline.same_members(&[42, 17]));
        assert!(inventory()
            .0
            .iter()
            .all(|row| baseline.contains_client(row)));
        for case in [
            "swapped_documents",
            "renamed_peer",
            "moved_peer",
            "resized_client",
            "decoration_replaced",
            "decoration_resized",
            "reused_peer",
            "reused_process",
        ] {
            let (mut clients, mut roots) = inventory();
            let mut owner = OWNER;
            match case {
                "swapped_documents" => {
                    clients[0].title = "Archive".into();
                    clients[1].title = "Ledger".into();
                    roots[0].title = "Ledger".into();
                    roots[1].title = "Archive".into();
                }
                "renamed_peer" => {
                    clients[1].title.push('!');
                    roots[0].title.push('!');
                }
                "moved_peer" => {
                    clients[1].bounds[0] += 8;
                    clients[1].frame_bounds[0] += 8;
                    roots[0].bounds[0] += 8;
                }
                "resized_client" => {
                    clients[0].bounds[2] -= 3;
                    roots[1].bounds[2] -= 3;
                }
                "decoration_replaced" => clients[0].frame += 1,
                "decoration_resized" => clients[0].frame_bounds[3] += 1,
                "reused_peer" => clients[1].window.1 += 1,
                "reused_process" => {
                    owner.1 += 1;
                    for client in &mut clients {
                        client.owner = owner;
                    }
                }
                _ => unreachable!(),
            }
            // Repeating the new, self-consistent proof alone would succeed.
            assert!(
                Binding::pair(APP, owner, TARGET, clients.clone(), roots).is_some(),
                "{case}"
            );
            assert!(
                !clients.iter().all(|row| baseline.contains_client(row)),
                "{case}"
            );
        }
    }

    #[test]
    fn incomplete_lists_and_pair_to_single_fallback_never_certify_an_observation() {
        let (clients, _) = inventory();
        let pair = Inventory::listed(&[17, 42], clients.clone()).unwrap();
        for ids in [&[17][..], &[17, 17], &[17, 99], &[17, 42, 99]] {
            assert!(!pair.same_members(ids));
            assert!(Inventory::listed(ids, clients.clone()).is_none());
        }
        let single = Inventory::listed(&[17], vec![]).unwrap();
        assert!(single.same_members(&[17]));
        assert!(!single.same_members(&[17, 42]));
        assert!(!single.contains_client(&clients[0]));
        assert!(Inventory::listed(&[17, 42], vec![clients[0].clone()]).is_none());
        let mut partial = clients;
        partial[1].title.clear();
        assert!(Inventory::listed(&[17, 42], partial).is_none());
    }

    #[test]
    fn continuation_expires_on_incomplete_or_changed_lists_even_if_the_selected_row_survives() {
        let (mut clients, roots) = inventory();
        let pair = Binding::pair(APP, OWNER, TARGET, clients.clone(), roots).unwrap();
        let listed = Inventory::listed(&[17, 42], clients.clone()).unwrap();
        let single = Inventory::listed(&[17], vec![]).unwrap();
        assert!(pair.still_listed(Some(&listed), 17));
        assert!(!pair.still_listed(Some(&listed), 42));
        assert!(!pair.still_listed(None, 17));
        assert!(!pair.still_listed(Some(&single), 17));
        clients.reverse();
        let reversed = Inventory::listed(&[42, 17], clients.clone()).unwrap();
        assert!(pair.still_listed(Some(&reversed), 17));
        clients[0].title = "History".into();
        let renamed = Inventory::listed(&[42, 17], clients).unwrap();
        assert!(!pair.still_listed(Some(&renamed), 17));
        let old_single = Binding::Single(*pair.root());
        assert!(old_single.still_listed(Some(&single), 17));
        assert!(!old_single.still_listed(Some(&listed), 17));
    }

    #[test]
    fn opposite_orders_and_both_native_geometry_sources_match_without_exposing_actions() {
        let (clients, roots) = inventory();
        let first = Binding::pair(APP, OWNER, TARGET, clients.clone(), roots.clone()).unwrap();
        let second = Binding::pair(
            APP,
            OWNER,
            clients[1].window,
            clients.clone(),
            roots.clone(),
        )
        .unwrap();
        assert_eq!(*first.root(), ":1.54/a");
        assert_eq!(*second.root(), ":1.54/b");
        assert_ne!(first, second);
        assert!(!first.single_window() && !second.single_window());
        assert_eq!(
            first,
            Binding::pair(
                APP,
                OWNER,
                TARGET,
                clients.into_iter().rev().collect(),
                roots.into_iter().rev().collect()
            )
            .unwrap()
        );
    }

    #[test]
    fn one_hint_or_incomplete_evidence_never_selects_a_root() {
        for case in [
            "missing_client",
            "missing_root",
            "third_client",
            "third_root",
            "crossed_geometry",
            "duplicate_titles",
            "duplicate_nodes",
            "title_changed",
            "empty",
            "truncated",
            "duplicate_geometry",
            "duplicate_frame",
            "nested",
            "missing_marker",
            "reused_target",
            "another_process",
            "reused_pid",
            "malformed_bounds",
            "wrong_screen",
            "application_alias",
        ] {
            let (mut clients, mut roots) = inventory();
            match case {
                "missing_client" => {
                    clients.pop();
                }
                "missing_root" => {
                    roots.remove(0);
                }
                "third_client" => clients.push(clients[0].clone()),
                "third_root" => roots.push(roots[0].clone()),
                "crossed_geometry" => {
                    roots[0].bounds = clients[0].bounds;
                    roots[1].bounds = clients[1].bounds;
                }
                "duplicate_titles" => {
                    clients[1].title = clients[0].title.clone();
                    roots[0].title = roots[1].title.clone();
                }
                "duplicate_nodes" => roots[0].node = roots[1].node,
                "title_changed" => roots[0].title.push('!'),
                "empty" | "truncated" => {
                    clients[1].title = if case == "empty" {
                        " ".into()
                    } else {
                        "x".repeat(81)
                    };
                    roots[0].title = clients[1].title.clone();
                }
                "duplicate_geometry" => {
                    clients[1].bounds = clients[0].bounds;
                    clients[1].frame_bounds = clients[0].frame_bounds;
                    roots[0].bounds = clients[0].frame_bounds;
                }
                "duplicate_frame" => clients[1].frame = clients[0].frame,
                "nested" => clients[1].frame = clients[0].window.0,
                "missing_marker" => clients[1].window.1 = 0,
                "reused_target" => clients[0].window.1 += 1,
                "another_process" => clients[1].owner.0 += 1,
                "reused_pid" => clients[1].owner.1 += 1,
                "malformed_bounds" => clients[0].bounds[2] = 0,
                "wrong_screen" => roots[1].bounds[0] += 1,
                "application_alias" => roots[0].node = APP,
                _ => unreachable!(),
            }
            assert!(
                Binding::pair(APP, OWNER, TARGET, clients, roots).is_none(),
                "{case}"
            );
        }
    }

    #[test]
    fn unchanged_selected_node_cannot_certify_a_changed_or_retired_sibling() {
        let (clients, roots) = inventory();
        let proof = Binding::pair(APP, OWNER, TARGET, clients.clone(), roots.clone()).unwrap();
        for case in ["replaced", "peer", "geometry", "title", "parent"] {
            let (mut clients, mut roots) = inventory();
            let mut app = APP;
            match case {
                "replaced" => clients[1].window.1 += 1,
                "peer" => roots[0].node = ":1.54/c",
                "geometry" => {
                    clients[1].bounds[0] += 1;
                    clients[1].frame_bounds[0] += 1;
                    roots[0].bounds[0] += 1;
                }
                "title" => {
                    clients[1].title.push('!');
                    roots[0].title.push('!');
                }
                "parent" => app = ":1.54/other",
                _ => unreachable!(),
            }
            let after = Binding::pair(app, OWNER, TARGET, clients, roots).unwrap();
            assert_eq!(proof.root(), after.root());
            assert_ne!(proof, after, "{case}");
        }
        let single = Binding::Single(*proof.root());
        assert!(single.single_window());
        assert_ne!(single, proof);
        assert!(!proof.single_window());
    }

    #[test]
    fn reject_wrong_parent_and_root_or_application_reentry() {
        let (clients, roots) = inventory();
        let binding = Binding::pair(APP, OWNER, TARGET, clients, roots).unwrap();
        assert!(binding.accepts_child(&"child", &"group", &"group"));
        assert!(!binding.accepts_child(&"child", &"group", &"peer"));
        for alias in [APP, ":1.54/a", ":1.54/b"] {
            assert!(!binding.accepts_child(&alias, &"group", &"group"));
        }
    }
}
