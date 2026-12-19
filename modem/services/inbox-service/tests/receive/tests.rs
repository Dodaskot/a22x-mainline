//! Exercise the same parser, asynchronous inbox and output as the executable.
//! These fixed inputs are independent of the Python generator.
use super::replay;

fn run(commands: &str) -> Vec<String> {
    let mut buffer = Vec::new();
    replay(commands.as_bytes(), &mut buffer);
    let output = String::from_utf8(buffer).unwrap();
    assert_eq!(output.lines().count(), commands.lines().count());
    output.lines().map(String::from).collect()
}

// The six columns are messages, transitions, SIM1 route observations,
// unread filenames, archived filenames and raw storage properties.
fn fields(row: &str) -> [&str; 6] {
    row.split('|').collect::<Vec<_>>().try_into().unwrap()
}

#[test]
fn wrapped_sequence_and_duplicate_archives_keep_both_originals_independent() {
    let rows = run(concat!(
        "new\n",
        "batch 4294967295 1 0201000001110000028100000862215121436500020041;",
        "0 0 0201000002110000028100000862215121436500020041;\n",
        "batch 1 0 0201000003110004028100000862215121436500020041;",
        "2 1 0201000004110004028100000862215121436500020041;\n",
        "foreign 1\ndelete 1\ndelete 2\npoll\n"
    ));
    const PRIMARY: &str = "ecd07db057f5f9c940468da48fd84332.sim1.hex";
    const SECONDARY: &str = "ecd07db057f5f9c940468da48fd84332.sim2.hex";
    const DUPES: &str =
        "1590f7b78f311f018c6a98593035656f.sim1.hex,1590f7b78f311f018c6a98593035656f.sim2.hex";
    assert_eq!(rows[0], "|||||");
    let [messages, events, routed, unread, read, storage] = fields(&rows[1]);
    assert_eq!(
        messages,
        "1/3/1/3030/41/2026-12-15T12:34:56+00:00/1,2/3/1/3030/41/2026-12-15T12:34:56+00:00/1"
    );
    assert_eq!(
        (events, routed, read, storage),
        ("+1,+2", PRIMARY, "", "1/0,2/0")
    );
    assert_eq!(unread, format!("{PRIMARY},{SECONDARY}"));
    let duplicates = fields(&rows[2]);
    assert_eq!(
        (duplicates[0], duplicates[1], duplicates[3], duplicates[4]),
        (messages, "", unread, DUPES)
    );
    let mut denied = duplicates;
    denied[1] = "InvalidArgs";
    assert_eq!(fields(&rows[3]), denied);
    let first = fields(&rows[4]);
    assert_eq!((first[1], first[3], first[5]), ("-1", SECONDARY, "2/0"));
    assert_eq!(first[4], format!("{DUPES},{PRIMARY}"));
    let last = fields(&rows[5]);
    assert_eq!((last[0], last[1], last[3], last[5]), ("", "-2", "", ""));
    assert_eq!(last[4], format!("{DUPES},{PRIMARY},{SECONDARY}"));
    assert_eq!(fields(&rows[6])[1], "");
    assert_eq!(fields(&rows[6])[4], last[4]);
}

#[test]
fn equal_concatenation_references_never_mix_sim_or_part_order() {
    let rows = run(concat!(
        "new\n",
        "batch 1 0 0201000001170040028100000862215121436500080500030702020059;",
        "2 1 0201000002170040028100000862215121436500080500030702010410;\n",
        "poll\n",
        "batch 3 0 0201000003170040028100000862215121436522080500030702010058;\n",
        "batch 4 1 0201000004170040028100000862215121436500080500030702020411;\n",
        "delete 1\n"
    ));
    let open = fields(&rows[1]);
    assert_eq!((open[0], open[1]), ("", ""));
    assert_eq!(rows[1], rows[2]);
    let first = fields(&rows[3]);
    let second = fields(&rows[4]);
    assert_eq!(first[0], "1/3/1/3030/5859/2026-12-15T12:34:56+05:30/2");
    assert_eq!((first[1], second[1]), ("+1", "+2"));
    assert_eq!(
        second[0],
        format!(
            "{},2/3/1/3030/d090d091/2026-12-15T12:34:56+00:00/2",
            first[0]
        )
    );
    let deleted = fields(&rows[5]);
    assert_eq!((deleted[1], deleted[5]), ("-1", "2/0"));
    for (column, suffix) in [(3, ".sim2.hex"), (4, ".sim1.hex")] {
        assert_eq!(deleted[column].split(',').count(), 2);
        assert!(deleted[column]
            .split(',')
            .all(|file| file.ends_with(suffix)));
    }
}

#[test]
fn gaps_publish_once_at_deadline_with_markers_for_all_three_missing_ranges() {
    let rows = run(concat!(
        "new\n",
        "batch 1 0 0201000001170040028100000862215121436500080500030805020042;",
        "2 0 0201000002170040028100000862215121436500080500030805040044;\n",
        "before\nexpired\npoll\n"
    ));
    assert_eq!(rows[1], rows[2]);
    assert_eq!(fields(&rows[2])[0], "");
    let due = fields(&rows[3]);
    assert_eq!(
        due[0],
        format!(
            "1/3/1/3030/{}/2026-12-15T12:34:56+00:00/2",
            super::hex(" […] B […] D […]".as_bytes())
        )
    );
    assert_eq!(due[1], "+1");
    assert_eq!(fields(&rows[4])[0], due[0]);
    assert_eq!(fields(&rows[4])[1], "");
}

#[test]
fn holding_binary_sim1_leaves_sim2_visible_and_deletable() {
    let rows = run(concat!(
        "new hold\n",
        "batch 5 0 02010000051200000281000004622151214365000358595a;",
        "6 1 02010000061200000281000004622151214365000358595a;\n",
        "delete 2\npoll\n"
    ));
    let received = fields(&rows[1]);
    assert_eq!((received[1], received[5]), ("+2", "2/0"));
    assert_eq!(received[2], "1b776f01d03ef7512d1b9271e7c20c79.sim1.hex");
    let done = fields(&rows[2]);
    assert_eq!(
        (done[0], done[1], done[3], done[4]),
        (
            "",
            "-2",
            received[2],
            "1b776f01d03ef7512d1b9271e7c20c79.sim2.hex"
        )
    );
    assert_eq!(fields(&rows[3])[3], received[2]);
}

#[test]
fn unproven_history_is_preserved_without_publication_for_either_slot() {
    for (slot, suffix) in [("legacy", ""), ("1", ".sim1"), ("2", ".sim2")] {
        let rows = run(&format!(
            "new history {slot} 0201000001110000028100000862215121436500020048\npoll\n"
        ));
        assert_eq!(
            rows[0],
            format!("|||c4fc526d5ff028dcd36a7efb7438d929{suffix}.hex||")
        );
        assert_eq!(rows[0], rows[1]);
    }
}

#[test]
fn different_binary_octets_survive_identical_display_text() {
    let rows = run(concat!(
        "new\n",
        "batch 1 0 02010000011200000281000004622151214365000358595a;\n",
        "batch 2 0 020100000212000002810000046221512143650003414243;\n",
        "poll\n"
    ));
    let first = fields(&rows[1]);
    let second = fields(&rows[2]);
    assert_eq!(second[0], format!("{0},{0}", first[0]));
    assert_eq!((second[1], second[4], second[5]), ("+1", "", "1/0,1/0"));
    assert_eq!(
        second[3],
        "1b776f01d03ef7512d1b9271e7c20c79.sim1.hex,3f531e25b4446a22e746e5bf7323ccdc.sim1.hex"
    );
    assert_eq!(fields(&rows[3])[1], "");
}

#[test]
fn mixed_drafts_follow_routing_and_only_mirrored_secondary_accepts_alias_delete() {
    for (mode, list, reply) in [
        (
            "ordered",
            "1:a,1:D1;2:z,2:D2;-1,-2,d1,d2;NotFound|",
            "InvalidArgs",
        ),
        (
            "send",
            "1:a,2:D1;2:z,2:D2;-1,-2,d1,d2;NotFound|",
            "InvalidArgs",
        ),
        (
            "mirror",
            "2:z,1:a,2:D1,2:D2;2:z,2:D1,2:D2;-1,-1,-2,-2,d1,d1,d2,d2;NotFound|",
            "-1,-2",
        ),
    ] {
        let rows = run(&format!("new {mode}\nbatch 1 1 020100000111000002810000086221512143650002007a;\nbatch 2 0 0201000002110000028100000862215121436500020061;\ncatalogue\nforeign 1\nforeign 2\n"));
        assert_eq!(rows[3], list);
        assert_eq!(fields(&rows[4])[1], "InvalidArgs");
        assert_eq!(fields(&rows[5])[1], reply);
        let archived = fields(&rows[5])[4];
        assert_eq!(
            archived,
            if mode == "mirror" {
                "8d72755ac34b7131c4b0e676109eb8e2.sim2.hex"
            } else {
                ""
            }
        );
    }
}
