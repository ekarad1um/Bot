use super::Decoder;

#[test]
fn events_split_anywhere_decode_the_same() {
    let body = "event: message_start\ndata: {\"a\":1}\n\n: keep-alive\n\ndata: x\ndata: y\r\n\r\ndata:z\n\n";
    let want = vec!["{\"a\":1}", "x\ny", "z"];
    for size in 1..body.len() {
        let mut decoder = Decoder::default();
        let got: Vec<String> = body
            .as_bytes()
            .chunks(size)
            .flat_map(|chunk| decoder.feed(chunk))
            .collect();
        assert_eq!(got, want, "chunks of {size} bytes");
    }
}

#[test]
fn multibyte_text_split_across_chunks_survives() {
    let body = "data: 你好 — ok\n\n".as_bytes();
    let mut decoder = Decoder::default();
    let mut got = decoder.feed(&body[..7]);
    got.extend(decoder.feed(&body[7..]));
    assert_eq!(got, vec!["你好 — ok"]);
}

#[test]
fn an_unfinished_event_is_held_back() {
    let mut decoder = Decoder::default();
    assert!(decoder.feed(b"data: partial\n").is_empty());
    assert_eq!(decoder.feed(b"\n"), vec!["partial"]);
}
