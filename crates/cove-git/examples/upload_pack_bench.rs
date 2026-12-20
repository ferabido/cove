//! Times `ferabido::serve::upload_pack` alone (E24.9, docs/perf/README.md): one protocol-v2 `fetch` of every
//! tip, answered into a byte counter, N times. No HTTP, no executor, no sideband framing by the server.
//!
//! `cargo run --release -p cove-git --example upload_pack_bench -- <bare repository> <commit> [runs]`

use std::io::{self, Cursor, Write};
use std::time::Instant;

struct Count(u64);
impl Write for Count {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0 += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn pkt(s: &str) -> Vec<u8> {
    format!("{:04x}{s}", s.len() + 4).into_bytes()
}

#[allow(clippy::print_stdout, clippy::unwrap_used, clippy::expect_used)]
fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("repository path");
    let head = args.next().expect("the commit to want");
    let runs: usize = args.next().map_or(5, |r| r.parse().unwrap());
    let repo = ferabido::OpenOptions::isolated().open(&path).unwrap();
    let mut request = Vec::new();
    request.extend(pkt("command=fetch\n"));
    request.extend(pkt("object-format=sha1\n"));
    request.extend(b"0001");
    request.extend(pkt("thin-pack\n"));
    request.extend(pkt("ofs-delta\n"));
    request.extend(pkt(&format!("want {head}\n")));
    request.extend(pkt("done\n"));
    request.extend(b"0000");
    for run in 0..runs {
        let mut options = ferabido::serve::UploadPackOptions::default();
        options.protocol = ferabido::serve::Protocol::V2;
        options.stateless_rpc = true;
        let cancel = ferabido::Cancel::new();
        let mut out = Count(0);
        let t = Instant::now();
        ferabido::serve::upload_pack(&repo, &options, Cursor::new(request.clone()), &mut out, &cancel)
            .unwrap();
        println!(
            "run {run}: {:.1} ms, {} bytes",
            t.elapsed().as_secs_f64() * 1e3,
            out.0
        );
    }
}
