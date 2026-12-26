//! Verification preserves failed observations, but only passing nodes enter publication.
use crate::{quality, types::Node};
use serde_json::Value;

pub struct Candidate(Node);
pub struct VerifiedNode(Node);
pub struct VerifiedBatch(Vec<Node>);

impl Candidate {
    pub fn from_raw(mut raw: Node) -> Self {
        raw.remove("_https_ok");
        raw.remove("_https");
        Self(raw)
    }
    pub fn verify(self, results: Node, require: &Value) -> Result<VerifiedNode, Node> {
        let mut node = self.0;
        let ok = quality::https_ok(&results, require);
        node.insert("_https_ok".into(), ok.into());
        node.insert("_https".into(), Value::Object(results));
        if ok {
            Ok(VerifiedNode(node))
        } else {
            Err(node)
        }
    }
}
impl VerifiedNode {
    pub fn into_node(self) -> Node {
        self.0
    }
}
impl VerifiedBatch {
    /// Legacy verified.json rows may lack per-site evidence. Never promote an unmarked row.
    pub fn from_records(mut rows: Vec<Node>, require: &Value) -> Self {
        rows.retain(|row| {
            quality::passes(row)
                && row
                    .get("_https")
                    .is_none_or(|v| v.as_object().is_some_and(|r| quality::https_ok(r, require)))
        });
        Self(rows)
    }
    pub fn nodes(&self) -> &[Node] {
        &self.0
    }
}
#[test]
fn verification_rejects_empty_failed_and_inconsistent_evidence() {
    use serde_json::json;
    let rules = json!({"cf":200});
    let raw = json!({"_https_ok":true}).as_object().unwrap().clone();
    assert!(Candidate::from_raw(raw.clone())
        .verify(Node::new(), &rules)
        .is_err());
    let mut bad = Candidate::from_raw(raw.clone())
        .verify(json!({"cf":[502,1]}).as_object().unwrap().clone(), &rules)
        .err()
        .unwrap();
    bad.insert("_https_ok".into(), true.into());
    let good = Candidate::from_raw(raw)
        .verify(json!({"cf":[200,3]}).as_object().unwrap().clone(), &rules)
        .unwrap()
        .into_node();
    let batch = VerifiedBatch::from_records(vec![bad, good], &rules);
    assert_eq!(batch.nodes().len(), 1);
    assert_eq!(batch.nodes()[0]["_https"]["cf"][1], 3);
}
