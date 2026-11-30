use x2x_title::{Command, Frame, Recording, ReplayError};

#[test]
fn synthetic_frame_replays_byte_for_byte() {
    let initial: Vec<u8> = (0_u8..32).collect();
    let mut frame = Frame::new(initial);
    frame.push(Command::Fill {
        target: 2..6,
        value: 0xEE,
    });
    frame.push(Command::Copy {
        source: 2..6,
        destination: 7,
    });
    frame.push(Command::Xor {
        target: 0..4,
        mask: 0x0F,
    });

    let recording = frame.record().expect("synthetic frame records");
    let expected = [
        0x0F, 0x0E, 0xE1, 0xE1, 0xEE, 0xEE, 0x06, 0xEE, 0xEE, 0xEE, 0xEE, 0x0B, 0x0C, 0x0D, 0x0E,
        0x0F, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x1B, 0x1C, 0x1D,
        0x1E, 0x1F,
    ];
    assert_eq!(recording.final_memory(), expected);

    let encoded = recording.encode();
    let decoded = Recording::decode(&encoded).expect("synthetic recording decodes");
    assert_eq!(decoded.encode(), encoded);
    assert_eq!(
        decoded.replay().expect("synthetic frame replays"),
        expected,
        "replay must compare every byte"
    );
    assert_eq!(
        decoded.replay().expect("repeated synthetic replay"),
        expected,
        "replay must restore initial memory every time"
    );
}

#[test]
fn synthetic_replay_rejects_truncation_and_corrupted_results() {
    let mut frame = Frame::new(vec![0x11; 16]);
    frame.push(Command::Fill {
        target: 4..8,
        value: 0x22,
    });
    let encoded = frame.record().expect("synthetic frame records").encode();
    for length in 0..encoded.len() {
        assert!(
            Recording::decode(&encoded[..length]).is_err(),
            "truncated prefix of length {length} was accepted"
        );
    }

    let mut corrupted = encoded.clone();
    let last = corrupted.len() - 1;
    corrupted[last] ^= 0x80;
    let decoded = Recording::decode(&corrupted).expect("structural corruption is decoded");
    assert_eq!(
        decoded.replay(),
        Err(ReplayError::MemoryMismatch {
            offset: 15,
            expected: corrupted[last],
            actual: 0x11,
        })
    );
}
