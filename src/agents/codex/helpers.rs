//! Codex startup checks the session meeting's researcher runs: a private
//! text-only model catalog, every inherited MCP server disabled for the
//! thread, and strict checks of the thread's features and MCP inventory.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use super::client::CodexClient;

/// A private one-model catalog from the home's own: text input only and NO
/// patch tool. The caller keeps the returned dir alive; the file is
/// `<dir>/model.json`. Used by the session meeting.
pub(crate) fn text_only_catalog(home: &std::path::Path, model_name: &str, context_window: Option<i64>) -> Result<tempfile::TempDir> {
    let source: Value=serde_json::from_slice(&std::fs::read(home.join("models_cache.json"))?)?;
    let mut model=source["models"].as_array().context("model catalog missing")?.iter()
        .find(|m|m["slug"]==model_name).context("the model is absent from the account catalog; test its connection first")?.clone();
    model["input_modalities"]=json!(["text"]);
    model["apply_patch_tool_type"]=Value::Null;
    if let Some(window)=context_window.filter(|w|*w>0) {model["context_window"]=json!(window);model["max_context_window"]=json!(window);}
    let temp=tempfile::Builder::new().prefix("bot-hq-catalog-").tempdir()?;
    std::fs::write(temp.path().join("model.json"),serde_json::to_vec(&json!({"models":[model]}))?)?;
    Ok(temp)
}

/// The thread's MCP inventory, checked strictly: complete (no cursor), and
/// every server disabled with no tools, resources or resource templates.
pub(crate) fn validate_mcp_inventory(status: &Value) -> Result<()> {
    ensure!(status.get("nextCursor").is_none_or(Value::is_null),"MCP inventory was not fully checked");
    for server in status["data"].as_array().context("MCP inventory missing")? {
        ensure!(server["tools"].as_object().is_some_and(serde_json::Map::is_empty),"an MCP server exposed a tool");
        for field in ["resources","resourceTemplates"] {
            ensure!(server[field].as_array().is_some_and(Vec::is_empty),"MCP {field} inventory is nonempty or missing");
        }
        ensure!(server["runtimeStatus"]=="disabled","MCP server must be disabled (got {})",server["runtimeStatus"]);
    }
    Ok(())
}

/// The home's configured MCP servers, each rewritten as a DISABLED per-thread
/// override. Used by the session meeting.
pub(crate) async fn disabled_mcp_config(client: &CodexClient, cwd: &std::path::Path) -> Result<serde_json::Map<String, Value>> {
    let resolved=client.request("config/read",json!({"includeLayers":false,"cwd":cwd})).await?;
    let mut servers=serde_json::Map::new();
    if let Some(configured)=resolved["config"].get("mcp_servers") {
        for (name,config) in configured.as_object().context("invalid MCP configuration")? {
            // Per-thread table overrides replace the transport definition.
            // Preserve its fields while disabling it; enabled=false alone
            // fails parsing even though no connection will be opened.
            let mut disabled=config.as_object().context("invalid MCP server configuration")?.clone();
            disabled.retain(|_,value|!value.is_null());
            disabled.insert("enabled".into(),json!(false));
            servers.insert(name.clone(),Value::Object(disabled));
        }
    }
    Ok(servers)
}

/// The thread's feature inventory, checked strictly: complete (no cursor),
/// every `off` name present and false, every `on` name present and true.
pub(crate) async fn check_features(client: &CodexClient, thread: &str, off: &[&str], on: &[&str]) -> Result<()> {
    let features=client.request("experimentalFeature/list",json!({"threadId":thread,"limit":1000})).await?;
    ensure!(features.get("nextCursor").is_none_or(Value::is_null),"feature inventory was not fully checked");
    let features=features["data"].as_array().context("feature inventory missing")?;
    for name in off {
        ensure!(features.iter().any(|f|f["name"]==*name && f["enabled"]==false),"feature {name} was not disabled");
    }
    for name in on {
        ensure!(features.iter().any(|f|f["name"]==*name && f["enabled"]==true),"feature {name} is not enabled");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::client::Incoming;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// A client whose fake server answers each request with what `answer`
    /// makes of its method and params.
    fn answering(answer: impl Fn(&str, &Value) -> Value + Send + 'static) -> (CodexClient, tokio::sync::mpsc::UnboundedReceiver<Incoming>) {
        let (client_side, server_side) = tokio::io::duplex(1 << 16);
        let (c_read, c_write) = tokio::io::split(client_side);
        let (s_read, mut s_write) = tokio::io::split(server_side);
        let started = CodexClient::start(c_read, c_write);
        tokio::spawn(async move {
            let mut lines = BufReader::new(s_read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let asked: Value = serde_json::from_str(&line).unwrap();
                let Some(id) = asked.get("id").cloned() else { continue };
                let result = answer(asked["method"].as_str().unwrap_or(""), &asked["params"]);
                let _ = s_write.write_all(format!("{}\n", json!({"id": id, "result": result})).as_bytes()).await;
            }
        });
        started
    }

    #[test]
    fn an_mcp_inventory_passes_only_complete_empty_and_disabled() {
        let empty=json!({"name":"fixture","tools":{},"resources":[],"resourceTemplates":[],"runtimeStatus":"disabled"});
        assert!(validate_mcp_inventory(&json!({"data":[empty.clone()],"nextCursor":null})).is_ok());
        assert!(validate_mcp_inventory(&json!({"data":[empty.clone()],"nextCursor":"more"})).is_err());
        for state in [Value::Null,json!("notStarted"),json!("starting"),json!("connected"),json!("unknown")] {
            let mut server=empty.clone();server["runtimeStatus"]=state;
            assert!(validate_mcp_inventory(&json!({"data":[server]})).is_err());
        }
        for field in ["tools","resources","resourceTemplates"] {
            let mut server=empty.clone();server.as_object_mut().unwrap().remove(field);
            assert!(validate_mcp_inventory(&json!({"data":[server]})).is_err());
        }
        for (field,value) in [("tools",json!({"read":{}})),("resources",json!([{"uri":"fixture://private"}])),("resourceTemplates",json!([{"uriTemplate":"fixture://{id}"}]))] {
            let mut server=empty.clone();server[field]=value;
            assert!(validate_mcp_inventory(&json!({"data":[server]})).is_err(),"{field}");
        }
    }

    /// The private catalog is the one model, text input only and no patch
    /// tool, at the context window asked for; a model the home's catalog
    /// lacks is refused.
    #[test]
    fn the_private_catalog_is_one_text_only_model_without_a_patch_tool() {
        let home=tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("models_cache.json"),json!({"models":[
            {"slug":"other","input_modalities":["text","image"]},
            {"slug":"fixture-model","input_modalities":["text","image"],"apply_patch_tool_type":"freeform","context_window":1000}
        ]}).to_string()).unwrap();
        let catalog=text_only_catalog(home.path(),"fixture-model",Some(4096)).unwrap();
        let written: Value=serde_json::from_slice(&std::fs::read(catalog.path().join("model.json")).unwrap()).unwrap();
        let models=written["models"].as_array().unwrap();
        assert_eq!(models.len(),1);
        assert_eq!(models[0]["slug"],"fixture-model");
        assert_eq!(models[0]["input_modalities"],json!(["text"]));
        assert!(models[0]["apply_patch_tool_type"].is_null());
        assert_eq!((models[0]["context_window"].clone(),models[0]["max_context_window"].clone()),(json!(4096),json!(4096)));
        assert!(text_only_catalog(home.path(),"absent-model",None).is_err());
    }

    /// Every configured MCP server comes back as a disabled per-thread
    /// override that keeps its transport fields and drops its nulls.
    #[tokio::test]
    async fn every_configured_mcp_server_is_disabled_with_its_transport_kept() {
        let (client,_incoming)=answering(|_,_| json!({"config":{"mcp_servers":{"inherited":{"enabled":true,"command":"false","args":["-x"],"tool_timeout_sec":null}}}}));
        let servers=disabled_mcp_config(&client,std::path::Path::new("/tmp")).await.unwrap();
        assert_eq!(Value::Object(servers),json!({"inherited":{"enabled":false,"command":"false","args":["-x"]}}));
        let (client,_incoming)=answering(|_,_| json!({"config":{}}));
        assert!(disabled_mcp_config(&client,std::path::Path::new("/tmp")).await.unwrap().is_empty());
    }

    /// A feature inventory passes only when it is complete and every named
    /// feature is there, off or on as asked.
    #[tokio::test]
    async fn a_feature_inventory_passes_only_complete_and_as_asked() {
        let both=json!([{"name":"shell_tool","enabled":false},{"name":"realtime_conversation","enabled":true}]);
        for (inventory,passes) in [
            (json!({"data":both.clone(),"nextCursor":null}),true),
            (json!({"data":both.clone(),"nextCursor":"more"}),false),
            (json!({"data":[{"name":"shell_tool","enabled":true},{"name":"realtime_conversation","enabled":true}]}),false),
            (json!({"data":[{"name":"shell_tool","enabled":false}]}),false),
        ] {
            let (client,_incoming)=answering(move |_,_| inventory.clone());
            assert_eq!(check_features(&client,"thr_1",&["shell_tool"],&["realtime_conversation"]).await.is_ok(),passes);
        }
    }
}
