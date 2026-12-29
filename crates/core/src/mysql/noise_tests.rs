//! A server that sends nonsense gets an error, whatever it sends.

use bytes::Bytes;

use super::{
    columns::{self, Reader},
    packets::{self, Decoder, Done, Fields, RawColumn},
    stream::Answer,
};
use crate::noise::{Dice, damage, each_seed};

/// A number the way packets write their lengths.
fn length(number: u64) -> Vec<u8> {
    let bytes = number.to_le_bytes();
    match number {
        0..=0xfa => vec![bytes[0]],
        0xfb..=0xffff => [&[0xfc][..], &bytes[..2]].concat(),
        0x1_0000..=0xff_ffff => [&[0xfd][..], &bytes[..3]].concat(),
        _ => [&[0xfe][..], &bytes[..]].concat(),
    }
}

fn string(text: &[u8]) -> Vec<u8> {
    [length(text.len() as u64), text.to_vec()].concat()
}

fn column(dice: &mut Dice, extended: bool) -> Vec<u8> {
    let mut packet = string(b"def");
    for _ in 0..5 {
        packet.extend(string(dice.pick(&[
            &b""[..],
            b"shop",
            b"orders",
            "größe".as_bytes(),
        ])));
    }
    if extended {
        let mut extra = Vec::new();
        for _ in 0..dice.below(3) {
            extra.push(dice.below(2) as u8);
            extra.extend(string(dice.pick(&[&b"json"[..], b"uuid", b"point", b""])));
        }
        packet.extend(string(&extra));
    }
    packet.push(0x0c);
    packet.extend([*dice.pick(&[45, 63, 255]), 0]);
    packet.extend((dice.next() as u32 >> dice.below(32)).to_le_bytes());
    packet.push(dice.byte());
    packet.extend((dice.next() as u16).to_le_bytes());
    packet.extend([dice.below(40) as u8, 0, 0]);
    packet
}

fn done(dice: &mut Dice) -> Vec<u8> {
    let mut packet = vec![*dice.pick(&[0, 0xfe])];
    packet.extend(length(dice.next() >> dice.below(64)));
    packet.extend(length(dice.next() >> dice.below(64)));
    packet.extend((dice.next() as u32).to_le_bytes());
    if dice.one_in(2) {
        packet.extend(string(b"Rows matched: 1  Changed: 1  Warnings: 0"));
    }
    packet
}

fn old_end(dice: &mut Dice) -> Vec<u8> {
    [&[0xfe][..], &(dice.next() as u32).to_le_bytes()].concat()
}

fn error(dice: &mut Dice) -> Vec<u8> {
    let mut packet = vec![0xff, dice.byte(), dice.byte()];
    if dice.one_in(2) {
        packet.extend(b"#42S02");
    }
    packet.extend(b"Table 'shop.nothing' doesn't exist");
    packet
}

fn row(dice: &mut Dice, cells: usize) -> Vec<u8> {
    let mut packet = Vec::new();
    for _ in 0..cells {
        match dice.below(5) {
            0 => packet.push(0xfb),
            1 => packet.extend(string(&dice.bytes(300))),
            _ => packet.extend(string(dice.pick(&[&b""[..], b"1", "né".as_bytes()]))),
        }
    }
    packet
}

fn any_packet(dice: &mut Dice) -> Vec<u8> {
    let mut packet = match dice.below(8) {
        0 => column(dice, false),
        1 => column(dice, true),
        2 => done(dice),
        3 => old_end(dice),
        4 => error(dice),
        5 => row(dice, 4),
        6 => length(dice.next() >> dice.below(64)),
        _ => return dice.bytes(60),
    };
    if !dice.one_in(4) {
        damage(dice, &mut packet);
    }
    packet
}

/// Everything that reads a single packet.
fn read(packet: &[u8]) -> String {
    let mut seen = String::new();
    for old in [false, true] {
        let column = RawColumn::parse(packet, old);
        if let Some(column) = &column {
            let reader = Reader::new(&[column.clone(), column.clone()]);
            seen += &format!("{:?}", reader.row(packet));
            seen += &format!("{:?}", columns::describe(column.clone()));
        }
        let end = Done::parse_end(packet, old);
        seen += &format!("{column:?} {end:?} {}", packets::is_end(packet, old));
    }
    seen += &format!("{:?} {}", Done::parse(packet), packets::is_error(packet));
    seen += &format!("{:?}", packets::error(packet));
    let mut fields = Fields(packet);
    while let Some(cell) = fields.cell() {
        assert!(cell.is_none_or(|cell| cell.len() < packet.len()));
    }
    let mut fields = Fields(packet);
    while fields.length().is_some() {}
    seen
}

#[test]
fn any_packet_is_read_or_refused() {
    each_seed(3000, any_packet, |packet| {
        assert_eq!(read(packet), read(packet));
        for end in 0..packet.len() {
            read(&packet[..end]);
        }
    });
}

#[test]
fn whole_packets_are_understood() {
    each_seed(
        500,
        |dice| (column(dice, false), column(dice, true), done(dice)),
        |(plain, extended, done)| {
            assert!(RawColumn::parse(plain, false).is_some());
            assert!(RawColumn::parse(extended, true).is_some());
            assert!(Done::parse(done).is_some());
        },
    );
}

fn framed(sequence: u8, body: &[u8]) -> Vec<u8> {
    let mut packet = (body.len() as u32).to_le_bytes()[..3].to_vec();
    packet.push(sequence);
    packet.extend_from_slice(body);
    packet
}

/// The packets in these bytes, if they arrive in pieces of these sizes.
fn decode(bytes: &[u8], sizes: &[usize]) -> (Vec<Bytes>, u8) {
    let mut decoder = Decoder::default();
    let mut packets = Vec::new();
    let (mut rest, mut sizes) = (bytes, sizes.iter().cycle());
    while !rest.is_empty() {
        let size = sizes.next().map_or(1, |size| *size.clamp(&1, &rest.len()));
        let (chunk, after) = rest.split_at(size);
        rest = after;
        decoder.push(chunk.into());
        while let Some(packet) = decoder.next() {
            packets.push(packet);
        }
    }
    (packets, decoder.sequence)
}

#[test]
fn packets_are_the_same_however_they_arrive() {
    let make = |dice: &mut Dice| {
        let bodies: Vec<_> = (0..dice.below(6)).map(|_| dice.bytes(40)).collect();
        let mut bytes = Vec::new();
        for (sequence, body) in bodies.iter().enumerate() {
            bytes.extend(framed(sequence as u8, body));
        }
        let is_whole = dice.one_in(3);
        if !is_whole {
            damage(dice, &mut bytes);
        }
        let sizes: Vec<_> = (0..1 + dice.below(5)).map(|_| 1 + dice.below(9)).collect();
        (bytes, sizes, is_whole.then_some(bodies))
    };
    each_seed(3000, make, |(bytes, sizes, bodies)| {
        let at_once = decode(bytes, &[bytes.len()]);
        assert_eq!(decode(bytes, sizes), at_once);
        let read: usize = at_once.0.iter().map(|packet| packet.len() + 4).sum();
        assert!(read <= bytes.len());
        if let Some(bodies) = bodies {
            assert_eq!(&at_once.0, bodies);
        }
    });
}

/// What a server answers to a small question, and whether it is as it
/// should be.
fn answer(dice: &mut Dice) -> (bool, Vec<Vec<u8>>, Option<usize>) {
    let old_ends = dice.one_in(2);
    let (columns, rows) = (1 + dice.below(4), dice.below(4));
    let mut packets = vec![length(columns as u64)];
    packets.extend((0..columns).map(|_| column(dice, false)));
    if old_ends {
        packets.push(old_end(dice));
    }
    packets.extend((0..rows).map(|_| row(dice, columns)));
    packets.push(match old_ends {
        true => old_end(dice),
        false => [&[0xfe, 0, 0][..], &(dice.next() as u32).to_le_bytes()].concat(),
    });
    if dice.one_in(3) {
        return (old_ends, packets, Some(rows));
    }
    for _ in 0..1 + dice.below(3) {
        let at = dice.below(packets.len());
        match dice.below(5) {
            0 => packets[at] = any_packet(dice),
            1 => drop(packets.remove(at)),
            // More columns than there can be.
            2 => packets[0] = length(u64::MAX >> dice.below(64)),
            _ => damage(dice, &mut packets[at]),
        }
    }
    (old_ends, packets, None)
}

#[test]
fn small_answers_end_or_are_refused() {
    each_seed(3000, answer, |(old_ends, packets, rows)| {
        let mut answer = Answer::new(*old_ends);
        let mut read = None;
        for packet in packets {
            match answer.packet(packet) {
                Ok(None) => {}
                Ok(Some(rows)) => {
                    read = Some(rows.len());
                    break;
                }
                Err(_) => break,
            }
        }
        if rows.is_some() {
            assert_eq!(read, *rows);
        }
    });
}

#[test]
fn the_most_columns_a_server_can_claim_are_counted() {
    let mut answer = Answer::new(true);
    assert_eq!(answer.packet(&length(u64::MAX)), Ok(None));
    assert_eq!(answer.packet(&[0xfb]), Ok(None));
}
