use super::sandbox::discovery::{ExecutableDiscovery, InventoryKind, ProbeResponse, ProgramLookup};
use crate::{
    core::conversation::ToolOutcome,
    engine::ports::tools::{ToolExecution, ToolSummary},
};
use serde_json::{Value, json};
use std::collections::HashMap;

impl ExecutableDiscovery<'_> {
    pub(crate) fn which(&self, names: &[&str], cancelled: &dyn Fn() -> bool) -> ToolExecution {
        if !agentd_probe::are_valid_program_names(names) {
            return ToolExecution::client_failure("expected 1–8 unique program basenames");
        }
        let response = self.discover(names, cancelled);
        if cancelled() {
            return ToolExecution::client_failure("cancelled");
        }
        DiscoveryReport::from_results(names, response).into_execution()
    }
}

impl InventoryKind<'_> {
    fn name(self) -> &'static str {
        match self {
            Self::Sandbox => "sandbox",
            Self::Workspace(_) => "workspace",
        }
    }

    fn display_path(self, root: &str, program: &str) -> String {
        match self {
            Self::Sandbox => format!("{root}/{program}"),
            Self::Workspace(_) => format!("/workspace/{root}/{program}"),
        }
    }
}

struct DiscoveryReport {
    inventories: serde_json::Map<String, Value>,
    found: Vec<bool>,
    errors: HashMap<&'static str, &'static str>,
}

impl DiscoveryReport {
    fn from_results(names: &[&str], response: ProbeResponse<'_>) -> Self {
        let mut report = Self {
            inventories: serde_json::Map::new(),
            found: vec![false; names.len()],
            errors: HashMap::new(),
        };
        for result in response.inventories {
            let inventory = result.inventory;
            let entries = match result.lookups {
                Err(error) => {
                    let code = error.code();
                    let entry = json!({"$error":code});
                    report.errors.insert(inventory.name(), code);
                    entry
                }
                Ok(lookups) => report.encode_inventory(inventory, names, lookups),
            };
            report.inventories.insert(inventory.name().into(), entries);
        }
        report
    }

    fn encode_inventory(
        &mut self,
        inventory: InventoryKind<'_>,
        names: &[&str],
        lookups: Vec<ProgramLookup<'_>>,
    ) -> Value {
        let mut paths = json!({});
        for ((name, lookup), found) in names.iter().zip(lookups).zip(&mut self.found) {
            paths[*name] = match lookup {
                ProgramLookup::NotFound => Value::Null,
                ProgramLookup::Found { root } => {
                    *found = true;
                    Value::String(inventory.display_path(root, name))
                }
            };
        }
        paths
    }

    fn into_execution(self) -> ToolExecution {
        let success = self.inventories.len() > self.errors.len();
        let text = Value::Object(self.inventories).to_string();
        let prefix = if success { 0 } else { "Error: ".len() };
        if text.len() + prefix > crate::configs::files::MAX_RESULT_BYTES {
            return ToolExecution::client_failure("result_too_large");
        }
        ToolExecution {
            outcome: if success {
                ToolOutcome::Succeeded(text)
            } else {
                ToolOutcome::Failed(text)
            },
            summary: ToolSummary::Discovery {
                success,
                errors: self.errors,
                requested: u32::try_from(self.found.len()).expect("bounded request"),
                count: self.found.into_iter().map(u32::from).sum(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn report(names: &[&str], roots: &[String], records: &[u8]) -> ToolExecution {
        let response = ProbeResponse::decode(
            records,
            names.len(),
            &[InventoryKind::Sandbox, InventoryKind::Workspace(roots)],
        )
        .unwrap();
        DiscoveryReport::from_results(names, response).into_execution()
    }

    #[test]
    fn total_failure_preserves_each_inventory_error() {
        let result = report(
            &["missing"],
            &["bin".into()],
            &[agentd_probe::UNAVAILABLE, agentd_probe::ACCESS_DENIED],
        );
        let ToolOutcome::Failed(text) = result.outcome else {
            panic!("expected failed discovery")
        };
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap(),
            json!({"sandbox":{"$error":"unavailable"},"workspace":{"$error":"access_denied"}})
        );
        assert!(
            matches!(result.summary,ToolSummary::Discovery{success:false,count:0,errors,..} if errors.len()==2)
        );
    }

    #[test]
    fn maximum_escaped_result_counts_each_program_once() {
        let names = (0..8).map(|n| format!("{n:064}")).collect::<Vec<_>>();
        let names = names.iter().map(String::as_str).collect::<Vec<_>>();
        let result = report(&names, &["\"".repeat(160)], &[1; 16]);
        assert!(matches!(result.outcome,ToolOutcome::Succeeded(text) if text.len()==4947));
        assert!(matches!(
            result.summary,
            ToolSummary::Discovery { count: 8, .. }
        ));
    }

    #[test]
    fn a_completed_miss_is_success_even_if_the_other_inventory_failed() {
        let result = report(&["x"], &["bin".into()], &[0, agentd_probe::ACCESS_DENIED]);
        assert!(
            matches!(result.outcome,ToolOutcome::Succeeded(text) if text==r#"{"sandbox":{"x":null},"workspace":{"$error":"access_denied"}}"#)
        );
        assert!(matches!(
            result.summary,
            ToolSummary::Discovery {
                count: 0,
                success: true,
                ..
            }
        ));
    }
}
