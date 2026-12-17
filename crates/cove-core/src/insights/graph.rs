//! The lanes of the commit graph: which column each commit sits in and which columns its lines use.

use serde::{Deserialize, Serialize};

/// A commit of the graph.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphCommit {
    /// The commit id (hex).
    pub id: String,
    /// The first line of the message.
    pub summary: String,
    /// The author's name.
    pub author: String,
    /// Author time, Unix seconds.
    pub time: i64,
    /// The parents (hex).
    pub parents: Vec<String>,
    /// The column of the commit.
    pub lane: usize,
    /// The columns of lines that run past this row from above to below.
    pub through: Vec<usize>,
    /// Whether a line comes in from above into the commit's column.
    pub from_above: bool,
    /// The columns the parents are reached in, first parent first (the same column means a straight line).
    pub parent_lanes: Vec<usize>,
}

/// The input of a graph row.
pub(super) struct Row {
    pub id: String,
    pub summary: String,
    pub author: String,
    pub time: i64,
    pub parents: Vec<String>,
}

/// Assigns lanes to commits listed newest first. Parents outside the list keep their lane to the bottom.
pub(super) fn layout(rows: Vec<Row>) -> Vec<GraphCommit> {
    // `lanes[i]` is the commit the line in column `i` is waiting for.
    let mut lanes: Vec<Option<String>> = Vec::new();
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let waiting: Vec<usize> = lanes
            .iter()
            .enumerate()
            .filter(|(_, l)| l.as_deref() == Some(row.id.as_str()))
            .map(|(i, _)| i)
            .collect();
        let from_above = !waiting.is_empty();
        let lane = waiting.first().copied().unwrap_or_else(|| free(&mut lanes));
        // Lines that end here.
        for &i in &waiting {
            lanes[i] = None;
        }
        let through: Vec<usize> = lanes
            .iter()
            .enumerate()
            .filter(|(i, l)| l.is_some() && *i != lane)
            .map(|(i, _)| i)
            .collect();
        let mut parent_lanes = Vec::new();
        for (n, parent) in row.parents.iter().enumerate() {
            let existing = lanes.iter().position(|l| l.as_deref() == Some(parent.as_str()));
            let target = match existing {
                Some(i) => i,
                None if n == 0 => {
                    lanes[lane] = Some(parent.clone());
                    lane
                }
                None => {
                    let i = free(&mut lanes);
                    lanes[i] = Some(parent.clone());
                    i
                }
            };
            parent_lanes.push(target);
        }
        out.push(GraphCommit {
            id: row.id,
            summary: row.summary,
            author: row.author,
            time: row.time,
            parents: row.parents,
            lane,
            through,
            from_above,
            parent_lanes,
        });
    }
    out
}

fn free(lanes: &mut Vec<Option<String>>) -> usize {
    match lanes.iter().position(Option::is_none) {
        Some(i) => i,
        None => {
            lanes.push(None);
            lanes.len() - 1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, parents: &[&str]) -> Row {
        Row {
            id: id.into(),
            summary: String::new(),
            author: String::new(),
            time: 0,
            parents: parents.iter().map(|p| (*p).to_owned()).collect(),
        }
    }

    #[test]
    fn a_merge_opens_a_second_lane_that_closes_at_the_fork() {
        // m merges a and b, both children of root.
        let graph = layout(vec![
            row("m", &["a", "b"]),
            row("a", &["root"]),
            row("b", &["root"]),
            row("root", &[]),
        ]);
        assert_eq!((graph[0].lane, graph[0].parent_lanes.clone()), (0, vec![0, 1]));
        assert_eq!((graph[1].lane, graph[1].through.clone()), (0, vec![1]));
        assert_eq!((graph[2].lane, graph[2].from_above), (1, true));
        assert_eq!((graph[3].lane, graph[3].from_above), (0, true));
        assert!(graph[3].through.is_empty());
    }

    #[test]
    fn a_straight_history_uses_one_lane() {
        let graph = layout(vec![row("c", &["b"]), row("b", &["a"]), row("a", &[])]);
        assert!(graph.iter().all(|g| g.lane == 0 && g.through.is_empty()));
        assert!(!graph[0].from_above && graph[1].from_above);
    }
}
