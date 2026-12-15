//! Render a typed, local timing report. Application strings and unrelated
//! journal lines never enter the document.
use anyhow::{Context, Result, ensure};
use cheetah_shell::timing::{Event, MARKER, MAX_ROWS, Report};
use std::{
    ffi::OsString,
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};

fn parse_log(input: impl BufRead) -> Result<Report> {
    let mut report = Report::default();
    for (number, line) in input.split(b'\n').enumerate() {
        let line = line?;
        let line = String::from_utf8_lossy(&line);
        let Some((_, data)) = line.split_once(MARKER) else {
            continue;
        };
        let event = serde_json::Deserializer::from_str(data)
            .into_iter::<Event>()
            .next()
            .context("missing timing event")?
            .with_context(|| format!("malformed timing event on line {}", number + 1))?;
        if let Event::Frame { row } = &event
            && let Some(previous) = report.frames.back()
        {
            ensure!(
                row.id > previous.id && row.start_us >= previous.start_us,
                "expected a single ordered compositor session"
            );
        }
        report.apply(event);
    }
    Ok(report)
}

fn document(report: &Report) -> Result<String> {
    ensure!(
        (1..=MAX_ROWS).contains(&report.frames.len()),
        "expected 1 to {MAX_ROWS} timing records"
    );
    // Serialize only the known numeric fields and enums, even for an
    // external trace. Escape HTML delimiters before entering script data.
    let json = serde_json::to_string(report)?
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026");
    Ok(include_str!("timeline.html").replacen("__REPORT__", &json, 1))
}

pub fn export(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let output = args.next().context("missing timeline output path")?;
    let report = if let Some(source) = args.next() {
        ensure!(
            source == "--log" || source == "--json",
            "expected --log or --json"
        );
        let input = args.next().context("missing trace file")?;
        ensure!(args.next().is_none(), "unexpected timeline argument");
        let input = BufReader::new(
            File::open(&input).with_context(|| format!("open {}", Path::new(&input).display()))?,
        );
        if source == "--log" {
            parse_log(input)?
        } else {
            serde_json::from_reader(input)?
        }
    } else {
        serde_json::from_slice(&super::send("inspect timeline")?)?
    };
    std::fs::write(&output, document(&report)?)?;
    super::line(format_args!(
        "Wrote {} frames to {}",
        report.frames.len(),
        Path::new(&output).display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    const FRAME: &str = r#"prefix cheetah-timing {"event":"frame","row":{"id":8,"path":"composed","reasons":["layout"],"start_us":100,"prepare_us":1,"render_us":2,"submit_us":3,"refresh_millihz":120000,"output_px":80,"repair_px":12,"gpu_ns":null,"completion":null}}"#;

    #[test]
    fn traces_join_late_results_and_only_embed_numeric_records() {
        let raw = format!(
            "{FRAME}\n{}",
            r#"unrelated journal data never embed me
cheetah-timing {"event":"gpu","id":8,"ns":66,"extra":"</script><script>never embed me</script>"}
cheetah-timing {"event":"completion","id":8,"timing":{"present_us":126,"ready_us":119,"sequence":5,"touch_to_present_us":28,"hw_clock":true}}"#
        );
        let report = parse_log(raw.as_bytes()).unwrap();
        assert_eq!(report.frames[0].gpu_ns, Some(66));
        assert_eq!(
            report.frames[0].completion.as_ref().unwrap().ready_us,
            Some(119)
        );
        let html = document(&report).unwrap();
        assert!(!html.contains("never embed me") && !html.contains("__REPORT__"));
        assert!(html.contains(r#""gpu_ns":66"#));
    }

    #[test]
    fn reject_empty_malformed_or_mixed_sessions() {
        assert!(document(&Report::default()).is_err());
        assert!(parse_log("cheetah-timing {".as_bytes()).is_err());
        assert!(parse_log(format!("{FRAME}\n{FRAME}").as_bytes()).is_err());
    }
}
