use a22x_profile_index::{voice, voice_table, Voice};

#[test]
fn both_ims_catalogues_match_the_selected_row_in_each_supported_encoding() {
    for (client, home, other) in [(6100, "00101", "001001"), (6200, "001001", "00101")] {
        let text = format!(
            r#"{{"voice_by_plmn":{{"{home}":{{"secure_client_port":{client},
            "secure_server_port":6101,"ringing_timer":60,"ringback_timer":61,
            "subscriber_timer":62}},"{other}":null}}}}"#
        );
        let expected = Voice::Profile {
            secure_client_port: client,
            secure_server_port: 6101,
            ringing_timer: 60,
            ringback_timer: 61,
            subscriber_timer: 62,
        };
        for bom in ["", "\u{feff}"] {
            let doc = format!("{bom}{text}");
            for buf in [
                doc.as_bytes().to_vec(),
                doc.encode_utf16().flat_map(u16::to_le_bytes).collect(),
                doc.encode_utf16().flat_map(u16::to_be_bytes).collect(),
                doc.chars().flat_map(|c| (c as u32).to_le_bytes()).collect(),
                doc.chars().flat_map(|c| (c as u32).to_be_bytes()).collect(),
            ] {
                let table = voice_table(&buf).unwrap();
                assert!(table.lookup(home) == expected);
                assert!(table.lookup(other) == Voice::Invalid);
                assert!(table.lookup("00102") == Voice::Absent);
                for key in [home, other, "00102", "0010"] {
                    assert!(table.lookup(key) == voice(&buf, key));
                }
            }
        }
    }
}
