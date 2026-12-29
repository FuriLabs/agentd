use crate::lookup::SearchInventory;
use agentd_probe::{are_valid_program_names, are_valid_workspace_roots};

pub(super) struct DiscoveryRequest<'a> {
    names: &'a [String],
    inventories: Vec<SearchInventory>,
}

impl<'a> DiscoveryRequest<'a> {
    pub(super) fn parse(args: &'a [String]) -> Option<Self> {
        let [sandbox, count, items @ ..] = args else {
            return None;
        };
        let (names, roots) = items.split_at_checked(count.parse().ok()?)?;
        if !are_valid_program_names(names) || !are_valid_workspace_roots(roots) {
            return None;
        }

        let mut inventories = match sandbox.as_str() {
            "1" => vec![SearchInventory::sandbox()],
            "0" if !roots.is_empty() => Vec::new(),
            _ => return None,
        };
        if !roots.is_empty() {
            inventories.push(SearchInventory::workspace(roots));
        }
        Some(Self { names, inventories })
    }

    pub(super) fn encoded_results(&self) -> Vec<u8> {
        self.inventories
            .iter()
            .flat_map(|inventory| inventory.search(self.names))
            .collect()
    }
}
