//! Registro em arquivo, para diagnosticar problemas (travamentos, erros,
//! quedas de conexão).
//!
//! Fica só neste PC, em `registros\` na pasta das configurações, um arquivo
//! por dia (`fss-AAAA-MM-DD.txt`, no máximo [`MAX_POR_DIA`] bytes e os
//! [`DIAS_GUARDADOS`] dias mais recentes). O FSS não manda o registro para
//! lugar nenhum: quem quiser ajuda exporta pelo botão em Configurações > Sobre
//! ([`exportar`]) e manda o arquivo.
//!
//! Antes de gravar, cada linha passa por [`limpar`]: IPs da internet ficam
//! mascarados, a chave do servidor e o convite do grupo nunca aparecem, e o
//! nome do usuário do Windows some dos caminhos de pasta.
//!
//! Cada linha vai para o disco na hora (flush): se o PC travar, a última linha
//! mostra onde o FSS estava. Ao abrir, se a execução anterior não terminou com
//! "FSS fechado", o registro avisa (e diz a hora da última linha).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Bytes por arquivo do dia; passou disso, o resto do dia não é gravado.
pub const MAX_POR_DIA: u64 = 8 * 1024 * 1024;

/// Arquivos (dias) guardados; os mais antigos são apagados ao abrir.
pub const DIAS_GUARDADOS: usize = 14;

/// O que a exportação junta, no máximo (dos mais novos para trás).
pub const MAX_EXPORTADO: usize = 8 * 1024 * 1024;

/// Última linha de uma execução que fechou direito.
const FECHOU: &str = "== FSS fechado";

struct Escritor {
    arquivo: File,
    dia: String,
    bytes: u64,
    cheio: bool,
}

static ESCRITOR: Mutex<Option<Escritor>> = Mutex::new(None);

/// A pasta dos registros.
pub fn pasta() -> Option<PathBuf> {
    Some(crate::config::caminho()?.parent()?.join("registros"))
}

/// Abre o registro do dia, apaga os antigos, anota se a execução anterior não
/// fechou direito e passa a gravar os pânicos. Sem pasta, não grava nada.
pub fn iniciar() {
    let Some(p) = pasta() else { return };
    if std::fs::create_dir_all(&p).is_err() {
        return;
    }
    let anterior = ultima_linha(&p);
    apagar_antigos(&p);
    abrir(&p, &agora().0);
    if let Some(l) = anterior.filter(|l| !l.contains(FECHOU)) {
        let hora = l.split(" [").next().unwrap_or_default().to_string();
        linha(
            "fss",
            &format!("== a execução anterior não fechou normalmente (última linha às {hora})"),
        );
    }
    let padrao = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        linha("fss", &format!("PÂNICO: {info}"));
        padrao(info);
    }));
}

/// Grava o fim de uma execução normal.
pub fn encerrar() {
    linha("fss", FECHOU);
}

/// Grava uma linha: `AAAA-MM-DD HH:MM:SS.mmm [origem] texto`.
pub fn linha(origem: &str, texto: &str) {
    let (dia, hora) = agora();
    let Ok(mut g) = ESCRITOR.lock() else { return };
    // Virou o dia: arquivo novo.
    if g.as_ref().is_some_and(|e| e.dia != dia) {
        *g = None;
        drop(g);
        if let Some(p) = pasta() {
            abrir(&p, &dia);
        }
        g = match ESCRITOR.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
    }
    let Some(e) = g.as_mut() else { return };
    if e.cheio {
        return;
    }
    let mut texto = format!("{dia} {hora} [{origem}] {}\n", limpar(texto));
    if e.bytes + texto.len() as u64 > MAX_POR_DIA {
        texto = format!("{dia} {hora} [fss] == registro do dia cheio: o resto do dia não é gravado\n");
        e.cheio = true;
    }
    if e.arquivo.write_all(texto.as_bytes()).is_ok() {
        e.bytes += texto.len() as u64;
        let _ = e.arquivo.flush();
    }
}

fn abrir(p: &Path, dia: &str) {
    let caminho = p.join(format!("fss-{dia}.txt"));
    let Ok(arquivo) = OpenOptions::new().create(true).append(true).open(&caminho) else {
        return;
    };
    let bytes = arquivo.metadata().map(|m| m.len()).unwrap_or(0);
    if let Ok(mut g) = ESCRITOR.lock() {
        *g = Some(Escritor {
            arquivo,
            dia: dia.to_string(),
            bytes,
            cheio: bytes >= MAX_POR_DIA,
        });
    }
}

/// Os arquivos de registro, do mais antigo para o mais novo (pelo nome, que
/// tem a data).
pub fn arquivos(p: &Path) -> Vec<PathBuf> {
    let mut lista: Vec<PathBuf> = std::fs::read_dir(p)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|c| {
            c.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("fss-") && n.ends_with(".txt"))
        })
        .collect();
    lista.sort();
    lista
}

fn apagar_antigos(p: &Path) {
    let lista = arquivos(p);
    let sobra = lista.len().saturating_sub(DIAS_GUARDADOS);
    for c in &lista[..sobra] {
        let _ = std::fs::remove_file(c);
    }
}

/// A última linha do registro mais novo (lê só o fim do arquivo).
fn ultima_linha(p: &Path) -> Option<String> {
    let caminho = arquivos(p).pop()?;
    let mut f = File::open(caminho).ok()?;
    let tamanho = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(tamanho.saturating_sub(4096))).ok()?;
    let mut fim = Vec::new();
    f.read_to_end(&mut fim).ok()?;
    String::from_utf8_lossy(&fim)
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(str::to_string)
}

/// Junta os registros num arquivo só, para mandar a quem vai ajudar: os mais
/// novos primeiro a entrar, até [`MAX_EXPORTADO`] bytes, em ordem de data.
/// Devolve quantos bytes gravou.
pub fn exportar(destino: &Path) -> io::Result<u64> {
    let p = pasta().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "sem pasta de registros"))?;
    exportar_de(&p, destino, MAX_EXPORTADO)
}

fn exportar_de(p: &Path, destino: &Path, maximo: usize) -> io::Result<u64> {
    let mut partes: Vec<(String, Vec<u8>)> = Vec::new();
    let mut total = 0usize;
    for c in arquivos(p).into_iter().rev() {
        let mut bytes = std::fs::read(&c)?;
        if total + bytes.len() > maximo {
            // Do arquivo que passa do limite, só o fim (as linhas mais novas).
            let cabe = maximo.saturating_sub(total);
            let corte = bytes.len() - cabe;
            // Corte no começo de uma linha: ela fica; no meio: vai para a próxima.
            let inicio = if corte == 0 || bytes[corte - 1] == b'\n' {
                corte
            } else {
                bytes[corte..]
                    .iter()
                    .position(|b| *b == b'\n')
                    .map_or(bytes.len(), |i| corte + i + 1)
            };
            bytes.drain(..inicio);
        }
        total += bytes.len();
        let nome = c
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        partes.push((nome, bytes));
        if total >= maximo {
            break;
        }
    }
    let (dia, hora) = agora();
    let mut saida = File::create(destino)?;
    writeln!(
        saida,
        "Registros do {} {} (exportados em {dia} {hora})",
        crate::NOME,
        crate::atualizacao::VERSAO
    )?;
    writeln!(
        saida,
        "Só deste PC. IPs mascarados, sem a chave do servidor nem o convite do grupo.\n"
    )?;
    for (nome, bytes) in partes.iter().rev() {
        writeln!(saida, "===== {nome} =====")?;
        saida.write_all(bytes)?;
        writeln!(saida)?;
    }
    saida.flush()?;
    Ok(saida.metadata()?.len())
}

/// A janela "Salvar como" do Windows, com o nome `FSS-registros-AAAA-MM-DD.txt`
/// já preenchido. `None`: a pessoa desistiu. `dono`: a janela do FSS.
#[cfg(windows)]
pub fn escolher_destino(dono: Option<isize>) -> Option<PathBuf> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Controls::Dialogs::{
        GetSaveFileNameW, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    let filtro: Vec<u16> = "Texto\0*.txt\0\0".encode_utf16().collect();
    let titulo: Vec<u16> = "Exportar os registros do FSS\0".encode_utf16().collect();
    let extensao: Vec<u16> = "txt\0".encode_utf16().collect();
    let mut arquivo = vec![0u16; 1024];
    let padrao: Vec<u16> = format!("FSS-registros-{}.txt", agora().0)
        .encode_utf16()
        .collect();
    arquivo[..padrao.len()].copy_from_slice(&padrao);
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: HWND(dono.unwrap_or(0) as *mut core::ffi::c_void),
        lpstrFilter: PCWSTR(filtro.as_ptr()),
        lpstrFile: PWSTR(arquivo.as_mut_ptr()),
        nMaxFile: arquivo.len() as u32,
        lpstrTitle: PCWSTR(titulo.as_ptr()),
        lpstrDefExt: PCWSTR(extensao.as_ptr()),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: todos os buffers vivem até o fim da chamada.
    if !unsafe { GetSaveFileNameW(&mut ofn) }.as_bool() {
        return None;
    }
    let fim = arquivo.iter().position(|c| *c == 0).unwrap_or(arquivo.len());
    Some(PathBuf::from(String::from_utf16_lossy(&arquivo[..fim])))
}

/// Fora do Windows: na pasta pessoal, sem perguntar.
#[cfg(not(windows))]
pub fn escolher_destino(_: Option<isize>) -> Option<PathBuf> {
    let casa = PathBuf::from(std::env::var_os("HOME")?);
    Some(casa.join(format!("FSS-registros-{}.txt", agora().0)))
}

/// O que nunca vai para o registro: IPs da internet (mascarados, como no
/// "Copiar detalhes"), a chave do servidor e o convite do grupo, e o nome do
/// usuário do Windows nos caminhos de pasta.
pub fn limpar(texto: &str) -> String {
    let mut s = crate::saida::mascarar_ips(texto);
    for prefixo in ["FSS1-", "FSSG-"] {
        let mut de = 0;
        while let Some(i) = s[de..].find(prefixo).map(|i| de + i) {
            let fim = s[i..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                .map_or(s.len(), |f| i + f);
            let troca = format!("{prefixo}(oculta)");
            s.replace_range(i..fim, &troca);
            de = i + troca.len();
        }
    }
    for separador in ['\\', '/'] {
        let marca = format!("{separador}Users{separador}");
        let mut de = 0;
        while let Some(i) = s[de..].find(&marca).map(|i| de + i) {
            let nome = i + marca.len();
            let fim = s[nome..]
                .find(['\\', '/', ' ', '"'])
                .map_or(s.len(), |f| nome + f);
            s.replace_range(nome..fim, "…");
            de = nome + "…".len();
        }
    }
    s
}

/// (data, hora) locais: "AAAA-MM-DD", "HH:MM:SS.mmm".
fn agora() -> (String, String) {
    #[cfg(windows)]
    {
        // SAFETY: só preenche a estrutura.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        (
            format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay),
            format!(
                "{:02}:{:02}:{:02}.{:03}",
                t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
            ),
        )
    }
    #[cfg(not(windows))]
    {
        // Fora do Windows: UTC (sem fuso).
        let s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let (dias, seg) = (s.as_secs() / 86_400, s.as_secs() % 86_400);
        let (a, m, d) = civil(dias as i64);
        (
            format!("{a:04}-{m:02}-{d:02}"),
            format!(
                "{:02}:{:02}:{:02}.{:03}",
                seg / 3600,
                seg / 60 % 60,
                seg % 60,
                s.subsec_millis()
            ),
        )
    }
}

/// Dias desde 1970-01-01 → (ano, mês, dia) (algoritmo de Howard Hinnant).
#[cfg(not(windows))]
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// O Windows, a versão dele e as placas de vídeo, para o começo do registro.
pub fn sistema() -> String {
    let placas: Vec<String> = fluxo_capture::list_adapters()
        .into_iter()
        .map(|a| format!("{} ({} MB)", a.name, a.dedicated_mb))
        .collect();
    format!(
        "{} | placas: {}",
        windows_versao(),
        if placas.is_empty() {
            "nenhuma achada".to_string()
        } else {
            placas.join(", ")
        }
    )
}

#[cfg(windows)]
fn windows_versao() -> String {
    use windows::core::w;
    use windows::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    };
    let texto = |nome: windows::core::PCWSTR| -> Option<String> {
        let mut buf = [0u16; 128];
        let mut tam = (buf.len() * 2) as u32;
        // SAFETY: buffer e tamanho corretos.
        unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
                nome,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut tam),
            )
        }
        .ok()
        .ok()?;
        let fim = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..fim]))
    };
    let mut ubr = 0u32;
    let mut tam = 4u32;
    // SAFETY: lê um DWORD.
    let _ = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("UBR"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut ubr as *mut u32).cast()),
            Some(&mut tam),
        )
    };
    let build: u32 = texto(w!("CurrentBuild"))
        .and_then(|b| b.parse().ok())
        .unwrap_or(0);
    // O registro ainda diz "Windows 10" no Windows 11: o build decide.
    let nome = if build >= 22_000 {
        "Windows 11"
    } else {
        "Windows 10"
    };
    format!(
        "{nome} {} (build {build}.{ubr})",
        texto(w!("DisplayVersion")).unwrap_or_default()
    )
}

#[cfg(not(windows))]
fn windows_versao() -> String {
    std::env::consts::OS.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limpar_tira_chave_convite_ip_e_usuario() {
        let t = limpar(
            "chave FSS1-ABCDE-FGHIJ e convite FSSG-QWERT-YUIOP; par 200.150.10.20:5000 \
             e 192.168.0.5; pasta C:\\Users\\Joao Silva\\AppData e /Users/ana/x",
        );
        assert!(!t.contains("ABCDE") && !t.contains("QWERT"), "{t}");
        assert!(t.contains("FSS1-(oculta)") && t.contains("FSSG-(oculta)"), "{t}");
        assert!(t.contains("200.150.*.*") && !t.contains("10.20"), "{t}");
        assert!(t.contains("192.168.0.5"), "IP da rede de casa fica: {t}");
        assert!(!t.contains("Joao") && !t.contains("ana"), "{t}");
        assert!(t.contains("C:\\Users\\…") && t.contains("/Users/…/x"), "{t}");
    }

    #[test]
    fn hora_tem_o_formato_certo() {
        let (dia, hora) = agora();
        assert_eq!(dia.len(), 10, "{dia}");
        assert_eq!(&dia[4..5], "-");
        assert_eq!(hora.len(), 12, "{hora}");
        assert_eq!(&hora[2..3], ":");
    }

    #[test]
    fn ultima_linha_e_ordem_dos_arquivos() {
        let p = std::env::temp_dir().join(format!("fss-registro-teste-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("fss-2026-12-01.txt"), "a\n").unwrap();
        std::fs::write(p.join("fss-2026-12-03.txt"), "x\ny\nultima\n\n").unwrap();
        std::fs::write(p.join("outro.txt"), "z").unwrap();
        let nomes: Vec<String> = arquivos(&p)
            .iter()
            .map(|c| c.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(nomes, ["fss-2026-12-01.txt", "fss-2026-12-03.txt"]);
        assert_eq!(ultima_linha(&p).as_deref(), Some("ultima"));
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn exportar_junta_em_ordem_e_corta_o_mais_antigo() {
        let p = std::env::temp_dir().join(format!("fss-exportar-teste-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("fss-2026-12-01.txt"), "velha 1\nvelha 2\nvelha 3\n").unwrap();
        std::fs::write(p.join("fss-2026-12-02.txt"), "nova 1\nnova 2\n").unwrap();
        let destino = p.join("saida.txt");
        // Tudo cabe: os dois dias, do mais antigo para o mais novo.
        exportar_de(&p, &destino, 1000).unwrap();
        let t = std::fs::read_to_string(&destino).unwrap();
        assert!(t.contains("Registros do"), "{t}");
        let (a, b) = (
            t.find("fss-2026-12-01").unwrap(),
            t.find("fss-2026-12-02").unwrap(),
        );
        assert!(a < b, "{t}");
        // Limite: o dia mais novo inteiro e só o fim do mais antigo, em linhas inteiras.
        exportar_de(&p, &destino, 22).unwrap();
        let t = std::fs::read_to_string(&destino).unwrap();
        assert!(t.contains("nova 1\nnova 2"), "{t}");
        assert!(t.contains("velha 3") && !t.contains("velha 1"), "{t}");
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn sistema_diz_o_windows() {
        let s = sistema();
        assert!(s.contains("placas:"), "{s}");
        #[cfg(windows)]
        assert!(s.starts_with("Windows 1"), "{s}");
    }
}
