//! Strongly-typed pipeline node states. A candidate cannot be published as
//! a new node until verification constructs a `VerifiedNode`.

use serde_json::Value;

use crate::{types::Node, util};

#[derive(Debug, Clone)]
pub struct Candidate(Node);

#[derive(Debug, Clone)]
pub struct VerifiedNode(Node);

impl Candidate {
    pub fn from_raw(raw: Node) -> Self {
        let mut clean = raw;
        clean.remove("_https_ok");
        clean.remove("_https");
        Self(clean)
    }

    pub fn as_node(&self) -> &Node {
        &self.0
    }

    pub fn into_node(self) -> Node {
        self.0
    }
}

impl VerifiedNode {
    pub fn verify(candidate: Candidate, https: &[(&str, u16, u16)]) -> Self {
        let mut node = candidate.into_node();
        let mut ok = !https.is_empty();
        let mut map = serde_json::Map::new();
        for (key, code, expect) in https {
            map.insert((*key).to_string(), serde_json::json!([code]));
            if code != expect {
                ok = false;
            }
        }
        node.insert("_https_ok".into(), Value::Bool(ok));
        node.insert("_https".into(), Value::Object(map));
        Self(node)
    }

    pub fn as_node(&self) -> &Node {
        &self.0
    }

    pub fn into_node(self) -> Node {
        self.0
    }

    pub fn is_publishable(&self) -> bool {
        util::https_verified(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn candidate_cannot_claim_verification_and_requires_https_pass() {
        let raw = json!({"type":"vless","server":"example.invalid","_https_ok":true})
            .as_object()
            .unwrap()
            .clone();
        let c = Candidate::from_raw(raw);
        assert!(!c.as_node().contains_key("_https_ok"));
        let good = VerifiedNode::verify(c.clone(), &[("gstatic", 204, 204), ("cf", 200, 200)]);
        assert!(good.is_publishable());
        let bad = VerifiedNode::verify(c, &[("gstatic", 204, 204), ("cf", 502, 200)]);
        assert!(!bad.is_publishable());
    }
}
