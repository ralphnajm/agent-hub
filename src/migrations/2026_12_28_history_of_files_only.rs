//! Histories are of files only: the commits of a whole repo are its graph's now
//! (`ar_store::git_graph`), so the rows without a path go, and nothing reads them again.

use ar_data::data_migrations::{EntityRow, Run, Script};
use ar_data::{Action, Error, Refused, Tx};

pub const SCRIPT: Script = Script { name: "2026_12_28_history_of_files_only", run };

const KINDS: [&str; 2] = ["git_history", "git_history_request"];

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let mut removed = 0;
    for kind in KINDS {
        let rows = run.read(|read| EntityRow::matching(read, kind, "json_extract(body, '$.path') IS NULL", &[]))?;
        if !rows.is_empty() {
            run.apply(&Remove { kind, rows: &rows })?;
        }
        removed += rows.len();
    }
    Ok(removed)
}

struct Remove<'a> {
    kind: &'static str,
    rows: &'a [EntityRow],
}

impl Action for Remove<'_> {
    fn name(&self) -> &'static str {
        "git.forget_repo_history"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        self.rows.iter().for_each(|row| row.delete(tx, self.kind));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use serde_json::json;

    use super::*;

    struct Put(&'static str, EntityRow);

    impl Action for Put {
        fn name(&self) -> &'static str {
            "test.put"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            self.1.put(tx, self.0);
            Ok(())
        }
    }

    #[test]
    fn a_repos_own_history_goes_and_its_files_stay() {
        let hub = Hub::in_memory().unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0);
        for (id, path) in [("/work/demo\n", json!(null)), ("/work/demo\na.txt", json!("a.txt"))] {
            let history =
                json!({"root": "/work/demo", "path": path, "head": null, "commits": [], "more": false, "at": 1});
            hub.apply(&Actor::App, &Put("git_history", EntityRow { id: id.into(), body: history })).unwrap();
            let request = json!({"root": "/work/demo", "path": path, "want": 100, "at": 1});
            hub.apply(&Actor::App, &Put("git_history_request", EntityRow { id: id.into(), body: request })).unwrap();
        }
        assert_eq!(super::super::run_one(&hub, SCRIPT), 2);
        let kept = hub.read(ar_store::git_history::all).unwrap();
        assert_eq!(kept.iter().map(|history| history.path.as_str()).collect::<Vec<_>>(), ["a.txt"]);
        assert_eq!(hub.read(ar_store::git_history::requests).unwrap().len(), 1);
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0, "once");
    }
}
