//! Which rows of a table are on the screen, and their order. Nothing here knows the UI, so a long sort can run on another thread.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

use crate::model::Row;

/// A column, and whether its smallest value comes first.
pub type By = (usize, bool);

/// A row before and after a change. A new row has no old one, and a deleted row has no new one.
pub type Change = (Option<Arc<Row>>, Option<Arc<Row>>);

/// No two rows are equal.
fn order(a: &Row, b: &Row, (column, ascending): By) -> Ordering {
    let order = match (a.cells.get(column), b.cells.get(column)) {
        (Some(a), Some(b)) => a.compare(b),
        _ => Ordering::Equal,
    };
    let order = if ascending { order } else { order.reverse() };
    order.then_with(|| a.uid.cmp(&b.uid))
}

/// The text of the search is in the row. `filter` is lower-case.
fn is_found(row: &Row, filter: &str) -> bool {
    filter.is_empty() || row.matches(filter)
}

/// The rows that the search finds, in their order.
pub fn arrange<'a>(rows: impl IntoIterator<Item = &'a Arc<Row>>, filter: &str, by: By) -> Vec<Arc<Row>> {
    let mut found: Vec<_> = rows.into_iter().filter(|row| is_found(row, filter)).cloned().collect();
    found.sort_unstable_by(|a, b| order(a, b, by));
    found
}

/// Brings the changes into a copy of the rows that was filled since they came. The old rows that come back are those of the copy.
pub fn replay(rows: &mut HashMap<Arc<str>, Arc<Row>>, changes: Vec<Change>) -> Vec<Change> {
    let one = |(old, new): Change| match (old, new) {
        (_, Some(new)) => (rows.insert(new.uid.clone(), new.clone()), Some(new)),
        (Some(old), None) => (rows.remove(&old.uid), None),
        (None, None) => (None, None),
    };
    changes.into_iter().map(one).collect()
}

/// Brings the changes into the result of `arrange` with the same `filter` and `by`. `false` when an old row is not in its place, so the order is not right.
pub fn change(visible: &mut Vec<Arc<Row>>, changes: impl IntoIterator<Item = Change>, filter: &str, by: By) -> bool {
    let mut is_right = true;
    for (old, new) in changes {
        if let Some(old) = old.filter(|row| is_found(row, filter)) {
            let at = visible.partition_point(|row| order(row, &old, by).is_lt());
            if visible.get(at).is_some_and(|row| row.uid == old.uid) {
                visible.remove(at);
            } else {
                is_right = false;
            }
        }
        if let Some(new) = new.filter(|row| is_found(row, filter)) {
            let at = visible.partition_point(|row| order(row, &new, by).is_lt());
            visible.insert(at, new);
        }
    }
    is_right
}

/// Runs `fill` on all rows. `visible` keeps its order and gets the new rows. `true` when a value of `column` changed, so the order can be wrong.
pub fn fill(rows: &mut HashMap<Arc<str>, Arc<Row>>, visible: &mut Vec<Arc<Row>>, column: usize, fill: impl Fn(&mut Row)) -> bool {
    // A row that `visible` shares would be copied.
    let uids: Vec<_> = visible.drain(..).map(|row| row.uid.clone()).collect();
    let mut is_moved = false;
    for row in rows.values_mut() {
        let row = Arc::make_mut(row);
        let old = row.cells.get(column).cloned();
        fill(row);
        is_moved |= row.cells.get(column) != old.as_ref();
    }
    visible.extend(uids.iter().filter_map(|uid| rows.get(uid)).cloned());
    is_moved
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Cell;

    fn row(uid: usize, value: usize) -> Arc<Row> {
        let kind = crate::kinds::KINDS.iter().find(|k| k.api.kind == "Namespace").unwrap();
        let mut row = kind.row(&serde_json::json!({"metadata": {"name": format!("name-{}", value % 5), "uid": format!("u{uid}")}}));
        row.cells = [Cell::text(format!("pod-{value}")), Cell::int(value as i64 % 3)].into();
        Arc::new(row)
    }

    #[test]
    fn a_fill_does_not_copy_the_rows() {
        let mut rows: HashMap<_, _> = (0..50).map(|i| row(i, i)).map(|r| (r.uid.clone(), r)).collect();
        let mut visible = arrange(rows.values(), "", (0, true));
        let before: Vec<_> = visible.iter().map(Arc::as_ptr).collect();
        assert!(!fill(&mut rows, &mut visible, 0, |row| row.cells[1] = Cell::int(7)));
        assert!(fill(&mut rows, &mut visible, 1, |row| row.cells[1] = Cell::int(8)));
        assert_eq!(visible.iter().map(Arc::as_ptr).collect::<Vec<_>>(), before);
        assert!(visible.iter().all(|r| r.cells[1] == Cell::int(8) && Arc::ptr_eq(r, &rows[&r.uid])));
    }

    #[test]
    fn changes_during_a_fill_are_not_lost() {
        let mut rows: HashMap<_, _> = (0..5).map(|i| row(i, i)).map(|r| (r.uid.clone(), r)).collect();
        let changes = vec![(Some(rows["u1"].clone()), None), (Some(rows["u2"].clone()), Some(row(2, 9))), (None, Some(row(7, 7))), (Some(row(2, 9)), Some(row(2, 8)))];
        let mut visible = arrange(rows.values(), "", (1, true));
        fill(&mut rows, &mut visible, 1, |row| row.cells[1] = Cell::int(-i64::from(row.uid.as_bytes()[1])));
        let mut visible = arrange(rows.values(), "", (1, true));
        let changes = replay(&mut rows, changes);
        assert!(change(&mut visible, changes, "", (1, true)));
        assert!(visible == arrange(rows.values(), "", (1, true)));
        assert_eq!((rows.len(), rows.contains_key("u1"), rows["u2"].cells[0].plain()), (5, false, "pod-8".into()));
    }

    #[test]
    fn changed_rows_go_to_their_place() {
        for by in [(0, true), (0, false), (1, true), (1, false), (9, true)] {
            for filter in ["", "name-3", "nothing"] {
                let mut all: Vec<_> = (0..50).map(|i| Some(row(i, i * 7 % 50))).collect();
                let mut visible = arrange(all.iter().flatten(), filter, by);
                for i in 0..200 {
                    let at = i * 13 % 50;
                    // Some rows are deleted, and come again later.
                    let new = (i % 7 != 0).then(|| row(at, i * 31 % 70));
                    let old = std::mem::replace(&mut all[at], new.clone());
                    assert!(change(&mut visible, [(old, new)], filter, by));
                    assert!(visible == arrange(all.iter().flatten(), filter, by));
                }
            }
        }
        let mut visible = arrange(&[row(1, 1)], "", (0, true));
        assert!(!change(&mut visible, [(Some(row(2, 2)), None)], "", (0, true)));
    }
}
