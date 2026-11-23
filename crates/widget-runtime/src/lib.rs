use anyhow::{Context, Result};
use rquickjs::{Context as JsContext, Runtime};
use superbird_protocol::{WidgetNode, WidgetSize};

/// Memory ceiling per QuickJS widget isolate (2 MiB) so 6+ widgets stay well under 15 MB total.
pub const WIDGET_MEMORY_LIMIT_BYTES: usize = 2 * 1024 * 1024;
pub const WIDGET_MAX_STACK_BYTES: usize = 256 * 1024;

/// Executes a `.ctapp` widget script inside a memory-capped QuickJS sandbox and
/// parses its returned declarative `WidgetNode` JSON tree.
pub struct WidgetSandbox {
    runtime: Runtime,
}

impl WidgetSandbox {
    pub fn new() -> Result<Self> {
        let runtime = Runtime::new().context("failed to initialize QuickJS runtime")?;
        runtime.set_memory_limit(WIDGET_MEMORY_LIMIT_BYTES);
        runtime.set_max_stack_size(WIDGET_MAX_STACK_BYTES);
        Ok(Self { runtime })
    }

    /// Evaluates `script_source` which must expose `globalThis.renderWidget(stateJson, sizeStr)`
    /// returning a JSON-serialized `WidgetNode`.
    pub fn render(
        &self,
        script_source: &str,
        state_json: &str,
        size: WidgetSize,
    ) -> Result<WidgetNode> {
        let ctx = JsContext::full(&self.runtime).context("failed to create QuickJS context")?;
        let size_str = serde_json::to_string(&size)?;

        let json_output: String = ctx.with(|ctx| -> Result<String> {
            ctx.eval::<(), _>(script_source)
                .context("failed to evaluate widget bundle")?;
            let call = format!(
                "JSON.stringify(globalThis.renderWidget({state_json}, {size_str}))"
            );
            let rendered: String = ctx
                .eval(call)
                .context("renderWidget(state, size) threw an error or did not return an object")?;
            Ok(rendered)
        })?;

        let tree: WidgetNode = serde_json::from_str(&json_output)
            .context("widget returned invalid WidgetNode JSON schema")?;
        Ok(tree)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_declarative_widget_in_sandbox() {
        let sandbox = WidgetSandbox::new().unwrap();
        let script = r#"
            globalThis.renderWidget = (state, size) => ({
                type: "row",
                space_between: true,
                children: [
                    { type: "text", value: state.room, style: "title", color: "primary" },
                    { type: "toggle", icon: "bulb", active: state.on, action: "toggle_room" }
                ]
            });
        "#;
        let tree = sandbox
            .render(script, r#"{"room":"Living Room","on":true}"#, WidgetSize::Medium3x1)
            .unwrap();
        match tree {
            WidgetNode::Row { children, .. } => assert_eq!(children.len(), 2),
            other => panic!("expected Row, got {other:?}"),
        }
    }
}
