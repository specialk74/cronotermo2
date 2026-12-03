//! Lettura/scrittura dei CSV giornalieri `<id><AAAA><GGG>.csv` (formato pandas, separatore `,`,
//! colonna `Data` con timestamp) e dei CSV "legacy" usati da `/data`, `/data2`, `/data4`.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, NaiveDateTime};
use serde_json::{Map, Value};

pub const DATE_COL: &str = "Data";

/// Contenuto di un CSV giornaliero.
#[derive(Debug, Default)]
pub struct DayFile {
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl DayFile {
    pub fn col(&self, name: &str) -> Option<usize> {
        self.header.iter().position(|h| h == name)
    }

    /// Coppie (timestamp, valore) per una colonna; i valori mancanti o non numerici diventano `None`
    /// (interrompono la linea nel grafico).
    pub fn series(&self, column: &str) -> Option<Vec<(NaiveDateTime, Option<f64>)>> {
        let ci = self.col(column)?;
        let di = self.col(DATE_COL)?;
        Some(
            self.rows
                .iter()
                .filter_map(|r| {
                    let t = parse_date(r.get(di)?)?;
                    let v = r.get(ci).and_then(|s| s.trim().parse::<f64>().ok()).filter(|v| v.is_finite());
                    Some((t, v))
                })
                .collect(),
        )
    }
}

/// Nel file convivono `2026-12-03 00:00:00` (righe riscritte da pandas) e `2026/12/03 20:47`.
pub fn parse_date(s: &str) -> Option<NaiveDateTime> {
    const FORMATS: [&str; 4] = ["%Y/%m/%d %H:%M", "%Y-%m-%d %H:%M:%S", "%Y/%m/%d %H:%M:%S", "%Y-%m-%d %H:%M"];
    let s = s.trim();
    FORMATS.iter().find_map(|f| NaiveDateTime::parse_from_str(s, f).ok())
}

pub fn day_file_path(data_dir: &Path, id: &str, day: &DateTime<Local>) -> PathBuf {
    data_dir.join(format!("{id}{}.csv", day.format("%Y%j")))
}

pub fn read_day_file(path: &Path) -> io::Result<Option<DayFile>> {
    let content = match fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut rdr = csv::ReaderBuilder::new()
        .flexible(true)
        .has_headers(true)
        .from_reader(content.as_bytes());
    let header = rdr.headers().map_err(io::Error::other)?.iter().map(str::to_string).collect();
    let rows = rdr
        .records()
        .filter_map(Result::ok)
        .map(|r| r.iter().map(str::to_string).collect())
        .collect();
    Ok(Some(DayFile { header, rows }))
}

/// Rappresentazione testuale di un valore JSON in una cella CSV (le stringhe senza virgolette).
pub fn cell(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Equivalente di `WriteToFile`: aggiunge una riga (campi di `values` + `Data`) al file del giorno.
/// Se il file ha già tutte le colonne la riga viene solo accodata, altrimenti il file viene
/// riscritto con l'unione delle colonne (le nuove prima di `Data`, come faceva pandas).
pub fn append_day_row(path: &Path, values: &Map<String, Value>, now: &DateTime<Local>) -> io::Result<()> {
    let mut row: Vec<(String, String)> = values
        .iter()
        .filter(|(k, _)| k.as_str() != "id" && k.as_str() != DATE_COL)
        .map(|(k, v)| (k.clone(), sanitize(&cell(v))))
        .collect();
    row.push((DATE_COL.into(), now.format("%Y/%m/%d %H:%M").to_string()));

    let existing = read_day_file(path)?;
    let Some(mut file) = existing else {
        // File nuovo: colonne in ordine alfabetico, `Data` in fondo.
        let header: Vec<&str> = row.iter().map(|(k, _)| k.as_str()).collect();
        let line: Vec<&str> = row.iter().map(|(_, v)| v.as_str()).collect();
        return fs::write(path, format!("{}\n{}\n", header.join(","), line.join(",")));
    };

    let missing: Vec<String> = row
        .iter()
        .filter(|(k, _)| file.col(k).is_none())
        .map(|(k, _)| k.clone())
        .collect();

    if missing.is_empty() {
        let line: Vec<&str> = file
            .header
            .iter()
            .map(|h| row.iter().find(|(k, _)| k == h).map(|(_, v)| v.as_str()).unwrap_or(""))
            .collect();
        let mut f = OpenOptions::new().append(true).open(path)?;
        return writeln!(f, "{}", line.join(","));
    }

    // Aggiunge le colonne mancanti prima di `Data` e riscrive tutto il file.
    let insert_at = file.col(DATE_COL).unwrap_or(file.header.len());
    for (i, name) in missing.into_iter().enumerate() {
        file.header.insert(insert_at + i, name);
        for r in &mut file.rows {
            if r.len() >= insert_at + i {
                r.insert(insert_at + i, String::new());
            }
        }
    }
    let new_row: Vec<String> = file
        .header
        .iter()
        .map(|h| row.iter().find(|(k, _)| k == h).map(|(_, v)| v.clone()).unwrap_or_default())
        .collect();
    file.rows.push(new_row);

    let mut out = String::new();
    out.push_str(&file.header.join(","));
    out.push('\n');
    for r in &file.rows {
        out.push_str(&r.join(","));
        out.push('\n');
    }
    let tmp = path.with_extension("csv.tmp");
    fs::write(&tmp, out)?;
    fs::rename(tmp, path)
}

/// Accoda testo a un file, scrivendo prima `header` se il file non esiste.
pub fn append_with_header(path: &Path, header: impl FnOnce() -> String, line: &str) -> io::Result<()> {
    let exists = path.exists();
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    if !exists {
        writeln!(f, "{}", header())?;
    }
    writeln!(f, "{line}")
}

/// Evita che un valore rompa la struttura del CSV.
fn sanitize(s: &str) -> String {
    s.replace([',', '\n', '\r', ';'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cronotermo-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn parses_both_date_formats() {
        assert!(parse_date("2026-12-03 00:01:00").is_some());
        assert!(parse_date("2026/12/03 20:47").is_some());
        assert!(parse_date("boh").is_none());
    }

    #[test]
    fn append_create_extend() {
        let d = tmpdir("append");
        let p = d.join("Cantina2026337.csv");
        let now = Local.with_ymd_and_hms(2026, 12, 3, 10, 0, 0).unwrap();
        let v = json!({"id": "Cantina", "11618": 21.38, "1": "44.64"});
        append_day_row(&p, v.as_object().unwrap(), &now).unwrap();
        append_day_row(&p, v.as_object().unwrap(), &now).unwrap();
        assert_eq!(
            fs::read_to_string(&p).unwrap(),
            "1,11618,Data\n44.64,21.38,2026/12/03 10:00\n44.64,21.38,2026/12/03 10:00\n"
        );
        let v2 = json!({"id": "Cantina", "11618": 22, "27651": 1001.5});
        append_day_row(&p, v2.as_object().unwrap(), &now).unwrap();
        let f = read_day_file(&p).unwrap().unwrap();
        assert_eq!(f.header, ["1", "11618", "27651", "Data"]);
        assert_eq!(f.rows[0], ["44.64", "21.38", "", "2026/12/03 10:00"]);
        assert_eq!(f.rows[2], ["", "22", "1001.5", "2026/12/03 10:00"]);
        let s = f.series("11618").unwrap();
        assert_eq!(s.len(), 3);
        assert_eq!(s[2].1, Some(22.0));
        fs::remove_dir_all(d).unwrap();
    }
}
