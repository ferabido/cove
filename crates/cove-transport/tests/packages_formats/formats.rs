//! Helpers of the format tests: users, authenticated requests, archives and multipart bodies.

#![allow(dead_code)]

use std::io::Write;

use cove_core::users::CreateUser;
use cove_core::{Actor, users};
use cove_test::{TestResponse, TestServer};

pub const PASSWORD: &str = "Tr0ub4dor&3";

pub async fn make_user(server: &TestServer, name: &str) {
    users::create_user(
        server.services(),
        &Actor::System,
        CreateUser {
            name: name.into(),
            email: format!("{name}@example.com"),
            password: Some(PASSWORD.into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

pub async fn server_with_alice_and_bob() -> TestServer {
    let server = TestServer::start().await;
    make_user(&server, "alice").await;
    make_user(&server, "bob").await;
    server
}

/// A request builder as `alice` (Basic).
pub fn as_user(builder: reqwest::RequestBuilder, user: &str) -> reqwest::RequestBuilder {
    builder.basic_auth(user, Some(PASSWORD))
}

pub async fn put(
    server: &TestServer,
    user: &str,
    path: &str,
    body: impl Into<reqwest::Body>,
) -> TestResponse {
    let client = server.client();
    client
        .send(as_user(client.reqwest().put(client.url(path)), user).body(body))
        .await
}

pub async fn put_ct(server: &TestServer, user: &str, path: &str, ct: &str, body: Vec<u8>) -> TestResponse {
    let client = server.client();
    client
        .send(
            as_user(client.reqwest().put(client.url(path)), user)
                .header("content-type", ct)
                .body(body),
        )
        .await
}

pub async fn post_ct(server: &TestServer, user: &str, path: &str, ct: &str, body: Vec<u8>) -> TestResponse {
    let client = server.client();
    client
        .send(
            as_user(client.reqwest().post(client.url(path)), user)
                .header("content-type", ct)
                .body(body),
        )
        .await
}

pub async fn delete(server: &TestServer, user: &str, path: &str) -> TestResponse {
    let client = server.client();
    client
        .send(as_user(client.reqwest().delete(client.url(path)), user))
        .await
}

pub async fn get_as(server: &TestServer, user: &str, path: &str) -> TestResponse {
    let client = server.client();
    client
        .send(as_user(client.reqwest().get(client.url(path)), user))
        .await
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A ZIP archive with stored members.
pub fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        out.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
        central.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0; 12]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out
}

/// A gzip-compressed tar archive.
pub fn tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, *data).unwrap();
    }
    let raw = tar.into_inner().unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&raw).unwrap();
    gz.finish().unwrap()
}

/// A multipart body: `(name, filename, data)`; returns the content type and the body.
pub fn multipart(parts: &[(&str, Option<&str>, &[u8])]) -> (String, Vec<u8>) {
    let boundary = "----cove-test-boundary";
    let mut body = Vec::new();
    for (name, filename, data) in parts {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match filename {
            Some(f) => body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{f}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes(),
            ),
            None => body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
            ),
        }
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// An access token of `user` with the scopes (for example `write:package`).
pub async fn make_token(server: &TestServer, user: &str, scopes: &str) -> String {
    let actor = users::user_actor(server.services(), &Actor::System, user.to_owned().into())
        .await
        .unwrap();
    let created = cove_core::tokens::create_token(
        server.services(),
        &actor,
        cove_core::tokens::CreateToken {
            name: format!("t-{}", scopes.replace([':', ','], "-")),
            scopes: cove_core::Scopes::parse(scopes).unwrap(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    created.secret.expose().to_owned()
}

/// `assert_status` that gives the response back by value (so it can be bound).
pub trait ExpectStatus: Sized {
    fn expect_status(self, status: u16) -> Self;
}

impl ExpectStatus for TestResponse {
    fn expect_status(self, status: u16) -> Self {
        self.assert_status(status);
        self
    }
}

/// An `ar` archive.
pub fn ar(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = b"!<arch>\n".to_vec();
    for (name, data) in members {
        out.extend_from_slice(
            format!(
                "{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
                0,
                0,
                0,
                "100644",
                data.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(b'\n');
        }
    }
    out
}

pub fn plain_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, *data).unwrap();
    }
    tar.into_inner().unwrap()
}

/// A Debian package whose control archive is compressed with `compression` (`gz`, `xz` or `zst`).
pub fn deb(name: &str, version: &str, arch: &str, compression: &str) -> Vec<u8> {
    let control = format!(
        "Package: {name}\nVersion: {version}\nArchitecture: {arch}\nMaintainer: Alice <alice@example.com>\nInstalled-Size: 12\nDepends: libc6\nDescription: A test package\n with a long description\n"
    );
    let tar = plain_tar(&[("./control", control.as_bytes())]);
    let (control_name, packed) = match compression {
        "xz" => {
            let mut out = Vec::new();
            lzma_rs::xz_compress(&mut &tar[..], &mut out).unwrap();
            ("control.tar.xz", out)
        }
        "zst" => ("control.tar.zst", zstd::encode_all(&tar[..], 3).unwrap()),
        _ => ("control.tar.gz", tar_gz_raw(&tar)),
    };
    let data = tar_gz(&[("./usr/share/doc/x", b"hi")]);
    ar(&[
        ("debian-binary", b"2.0\n"),
        (control_name, &packed),
        ("data.tar.gz", &data),
    ])
}

fn tar_gz_raw(tar: &[u8]) -> Vec<u8> {
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(tar).unwrap();
    gz.finish().unwrap()
}

/// An Alpine package: a control stream with `.PKGINFO` and a data stream.
pub fn apk(name: &str, version: &str, arch: &str) -> Vec<u8> {
    let info = format!(
        "# Generated by test\npkgname = {name}\npkgver = {version}\npkgdesc = A test package\nurl = https://example.com\nbuilddate = 1700000000\npackager = Alice\nsize = 1234\narch = {arch}\norigin = {name}\nlicense = MIT\ndepend = so:libc.musl-x86_64.so.1\ndatahash = 00\n"
    );
    let control = tar_gz_raw(&plain_tar(&[(".PKGINFO", info.as_bytes())]));
    let data = tar_gz_raw(&plain_tar(&[("usr/bin/hello", b"#!/bin/sh\n")]));
    [control, data].concat()
}

pub enum Tag<'a> {
    Str(&'a str),
    Strs(Vec<&'a str>),
    Int(u32),
    Ints(Vec<u32>),
}

fn header(tags: &[(u32, Tag)]) -> Vec<u8> {
    let mut store = Vec::new();
    let mut entries = Vec::new();
    let mut sorted: Vec<&(u32, Tag)> = tags.iter().collect();
    sorted.sort_by_key(|(t, _)| *t);
    for (tag, value) in sorted {
        let (kind, count) = match value {
            Tag::Str(_) => (6_u32, 1_u32),
            Tag::Strs(v) => (8, v.len() as u32),
            Tag::Int(_) => (4, 1),
            Tag::Ints(v) => (4, v.len() as u32),
        };
        if kind == 4 {
            while store.len() % 4 != 0 {
                store.push(0);
            }
        }
        let offset = store.len() as u32;
        match value {
            Tag::Str(s) => {
                store.extend_from_slice(s.as_bytes());
                store.push(0);
            }
            Tag::Strs(v) => {
                for s in v {
                    store.extend_from_slice(s.as_bytes());
                    store.push(0);
                }
            }
            Tag::Int(i) => store.extend_from_slice(&i.to_be_bytes()),
            Tag::Ints(v) => {
                for i in v {
                    store.extend_from_slice(&i.to_be_bytes());
                }
            }
        }
        entries.extend_from_slice(&tag.to_be_bytes());
        entries.extend_from_slice(&kind.to_be_bytes());
        entries.extend_from_slice(&offset.to_be_bytes());
        entries.extend_from_slice(&count.to_be_bytes());
    }
    let mut out = vec![0x8e, 0xad, 0xe8, 0x01, 0, 0, 0, 0];
    out.extend_from_slice(&(tags.len() as u32).to_be_bytes());
    out.extend_from_slice(&(store.len() as u32).to_be_bytes());
    out.extend_from_slice(&entries);
    out.extend_from_slice(&store);
    out
}

/// An RPM package with a lead, a signature header, a main header and a payload.
pub fn rpm(name: &str, version: &str, release: &str, arch: &str) -> Vec<u8> {
    let mut out = vec![0xed, 0xab, 0xee, 0xdb, 3, 0, 0, 0, 0, 1];
    out.extend_from_slice(&[0; 96 - 10]);
    out.extend_from_slice(&header(&[(1000, Tag::Int(1))]));
    while out.len() % 8 != 0 {
        out.push(0);
    }
    let own = format!("{name} = {version}-{release}");
    let main = header(&[
        (1000, Tag::Str(name)),
        (1001, Tag::Str(version)),
        (1002, Tag::Str(release)),
        (1004, Tag::Str("A test package")),
        (1005, Tag::Str("A test package with a longer description")),
        (1006, Tag::Int(1_700_000_000)),
        (1009, Tag::Int(4096)),
        (1014, Tag::Str("MIT")),
        (1020, Tag::Str("https://example.com")),
        (1022, Tag::Str(arch)),
        (1044, Tag::Str("src.rpm")),
        (1047, Tag::Strs(vec![name])),
        (1112, Tag::Ints(vec![8])),
        (1113, Tag::Strs(vec![&own[own.find('=').unwrap() + 2..]])),
        (1048, Tag::Ints(vec![0, 1 << 24])),
        (1049, Tag::Strs(vec!["/bin/sh", "rpmlib(CompressedFileNames)"])),
        (1050, Tag::Strs(vec!["", "3.0.4-1"])),
        (1116, Tag::Ints(vec![0, 1])),
        (1117, Tag::Strs(vec!["hello", "README"])),
        (1118, Tag::Strs(vec!["/usr/bin/", "/usr/share/doc/"])),
    ]);
    out.extend_from_slice(&main);
    out.extend_from_slice(b"payload-bytes");
    out
}
