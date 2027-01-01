//! The part of the graph around one record, small enough to take in.

use super::{Knowledge, LinkKind};
use crate::arch::{Edge, Node, View};

const MAX_LINKED: usize = 4;
const MAX_TOPICS: usize = 2;

/// Something in the picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Near {
    Record(u32),
    Topic(String),
}

/// What's near a record, with itself first. `view` has a box for each of
/// `nodes` and the arrows between them, ready to be laid out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Around {
    pub nodes: Vec<Near>,
    pub view: View,
}

impl Around {
    fn add(&mut self, near: Near) -> usize {
        if let Some(at) = self.nodes.iter().position(|known| *known == near) {
            return at;
        }
        self.view.nodes.push(Node {
            id: self.nodes.len().to_string(),
            outside: false,
        });
        self.nodes.push(near);
        self.nodes.len() - 1
    }

    fn join(&mut self, from: usize, to: usize, label: &str) {
        self.view.edges.push(Edge {
            from,
            to,
            labels: Some(label)
                .filter(|label| !label.is_empty())
                .map(str::to_string)
                .into_iter()
                .collect(),
            steps: Vec::new(),
        });
    }
}

impl Knowledge {
    /// What a record is linked to, what it's about, and one other record about
    /// each of those. `None` once it's gone.
    pub fn around(&self, id: u32) -> Option<Around> {
        let record = self.get(id)?;
        let mut around = Around::default();
        let center = around.add(Near::Record(id));

        let mut links: Vec<_> = self.links_of(id).collect();
        // What changes how much it counts comes first.
        links.sort_by_key(|link| match link.kind {
            LinkKind::ConflictsWith => 0,
            LinkKind::Replaces => 1,
            LinkKind::FollowsFrom => 2,
            LinkKind::SimilarTo => 3,
        });
        for link in links.into_iter().take(MAX_LINKED) {
            let from = around.add(Near::Record(link.from));
            let to = around.add(Near::Record(link.to));
            around.join(from, to, link.kind.label());
        }
        for topic in record.topics.iter().take(MAX_TOPICS) {
            let at = around.add(Near::Topic(topic.clone()));
            around.join(center, at, "");
            // The one shown most says most about the topic.
            let other = self
                .records()
                .filter(|other| {
                    other.topics.contains(topic)
                        && self.is_active(other.id)
                        && !around.nodes.contains(&Near::Record(other.id))
                })
                .max_by_key(|other| (other.by_human, other.evidence.len(), other.at))
                .map(|other| other.id);
            if let Some(other) = other {
                let to = around.add(Near::Record(other));
                around.join(at, to, "");
            }
        }
        Some(around)
    }
}
