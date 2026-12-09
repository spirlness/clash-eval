//! 节点清洗：把订阅里的脏字段修正成 mihomo 内核能接受的形式。
//!
//! 由 U1 实现。

use crate::types::Node;

/// 返回清洗后的副本；无法修复则返回 `None`。
pub fn clean_node(_node: &Node) -> Option<Node> {
    unimplemented!()
}
