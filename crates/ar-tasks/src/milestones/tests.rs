use super::*;

#[test]
fn milestone_ids_show_as_m_dash_and_are_stored_as_m() {
    assert_eq!(MilestoneId(4).to_string(), "M-4");
    assert_eq!(MilestoneId(4).key(), "m4");
    for ok in ["M-4", "m-4", " m4 ", "M4"] {
        assert_eq!(ok.parse::<MilestoneId>(), Ok(MilestoneId(4)), "{ok}");
    }
    for bad in ["4", "P-4", "M-", "M-0", "mm4", "Document editor"] {
        assert!(bad.parse::<MilestoneId>().is_err(), "{bad}");
    }
    assert_eq!(serde_json::to_string(&MilestoneId(4)).unwrap(), "\"m4\"");
    assert_eq!(serde_json::from_str::<MilestoneId>("\"m4\"").unwrap(), MilestoneId(4));
}

#[test]
fn milestones_are_sorted_by_their_order_then_name() {
    let make = |id: u64, name: &str, order: f64| ProjectMilestone {
        id: MilestoneId(id),
        project: ProjectId(1),
        name: name.into(),
        description: String::new(),
        target: None,
        sort_order: order,
        created: 0,
        updated: 0,
        archived: false,
        remote: None,
    };
    let mut found = vec![make(1, "Zed", 0.0), make(2, "beta", 1.0), make(3, "Alpha", 1.0), make(4, "First", -1.0)];
    sort(&mut found);
    let names: Vec<&str> = found.iter().map(|found| found.name.as_str()).collect();
    assert_eq!(names, ["First", "Zed", "Alpha", "beta"]);
}
