use std::sync::Arc;
use std::time::SystemTime;

use rune::{Mods, Tx};

use crate::model::{Entry, Location};
use crate::{State, actions, click, compare, model, preview, settings, showcase, switch};

use super::scene_file;

/// A file of the preview's scenes, its id its name.
pub(crate) fn preview_entry(name: &str) -> Entry {
    scene_file(name, None)
}

/// The left pane on the simulated drive listing `list`, `at` selected and in the preview.
pub(crate) fn mock_scene(s: &mut State, list: Vec<Entry>, at: &str) {
    s.panes[0].go(Location::Mock(Vec::new()));
    s.panes[0].set_entries(Ok(list));
    click(s, 0, at, Mods::default());
    preview::open(s, 0);
}

/// A folder of sample pictures in %TEMP%, the left pane on it, and its landscape in the
/// preview (`setup` decodes it).
pub(crate) fn preview_scene(s: &mut State) {
    let dir = std::env::temp_dir().join("openexplorer-preview-scene");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(dir.join("Plantas"));
    let landscape = concat!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="1200" viewBox="0 0 1600 1200">"##,
        r##"<defs><linearGradient id="sky" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#5b8fd6"/><stop offset="1" stop-color="#e8c9b0"/></linearGradient>"##,
        r##"<linearGradient id="lake" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#c7b3c0"/><stop offset="1" stop-color="#6d86a8"/></linearGradient></defs>"##,
        r##"<rect width="1600" height="700" fill="url(#sky)"/><circle cx="1090" cy="430" r="90" fill="#fff6dc"/>"##,
        r##"<path d="M0 540 Q200 430 420 500 T860 470 T1250 420 T1600 470 V700 H0Z" fill="#9aa0c8"/>"##,
        r##"<path d="M0 620 Q260 520 520 600 T1000 580 T1600 560 V700 H0Z" fill="#6f7fa8"/>"##,
        r##"<rect y="700" width="1600" height="230" fill="url(#lake)"/>"##,
        r##"<path d="M0 930 Q400 860 800 900 T1600 880 V1200 H0Z" fill="#4f8a3e"/>"##,
        r##"<rect x="680" y="860" width="170" height="110" fill="#efe4d0"/><path d="M660 865 L765 790 L870 865Z" fill="#b5483a"/><rect x="745" y="905" width="36" height="65" fill="#6b4a32"/>"##,
        r##"<path d="M120 1000 L190 760 L260 1000Z M300 1020 L370 700 L440 1020Z M1220 1010 L1300 720 L1380 1010Z M1400 1030 L1470 780 L1540 1030Z" fill="#244a33"/>"##,
        "</svg>"
    );
    let _ = std::fs::write(dir.join("fachada_render_final.svg"), landscape);
    let _ = std::fs::copy(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icon.png"), dir.join("logo.png"));
    let _ = std::fs::write(dir.join("IMG_2041.DNG"), "dng");
    let _ = std::fs::write(dir.join("notas da reunião.txt"), "txt");
    switch(s, 0, Location::Local(dir));
    click(s, 0, "fachada_render_final.svg", Mods::default());
    preview::open(s, 0);
}

/// An SVG document containing `<text>` elements opened in the Space preview (`R2.6a`).
pub(crate) fn preview_svg_text_scene(s: &mut State) {
    let dir = std::env::temp_dir().join("openexplorer-preview-svg-text-scene");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let svg = concat!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="800" height="400" viewBox="0 0 800 400">"##,
        r##"<rect width="800" height="400" rx="16" fill="#f8fafc"/>"##,
        r##"<rect x="40" y="40" width="720" height="320" rx="12" fill="#e2e8f0" stroke="#94a3b8" stroke-width="2"/>"##,
        r##"<text x="80" y="160" font-size="44" font-weight="700" fill="#0f172a">Open Explorer SVG</text>"##,
        r##"<text x="80" y="230" font-size="24" fill="#334155">Vector text &amp; typography preview</text>"##,
        "</svg>"
    );
    let _ = std::fs::write(dir.join("typography.svg"), svg);
    switch(s, 0, Location::Local(dir));
    click(s, 0, "typography.svg", Mods::default());
    preview::open(s, 0);
}

pub(crate) fn scene_png_bytes(w: u32, h: u32, sun: bool) -> Vec<u8> {
    let img = image::RgbaImage::from_fn(w, h, |x, y| {
        let horizon = (h * 58) / 100;
        let cx = (w * 78) / 100;
        let cy = (h * 24) / 100;
        let r = (w.min(h) / 9).max(6);
        let dx = x.abs_diff(cx);
        let dy = y.abs_diff(cy);
        if sun && dx * dx + dy * dy <= r * r {
            return image::Rgba([255, 243, 196, 255]);
        }
        let house_l = (w * 32) / 100;
        let house_r = (w * 68) / 100;
        let house_t = (h * 46) / 100;
        let house_b = (h * 78) / 100;
        let roof_t = (h * 26) / 100;
        if x >= house_l && x <= house_r && y >= house_t && y <= house_b {
            return if sun { image::Rgba([247, 239, 226, 255]) } else { image::Rgba([229, 217, 195, 255]) };
        }
        if y >= roof_t && y < house_t && house_t > roof_t {
            let frac = (y - roof_t) as f32 / (house_t - roof_t) as f32;
            let mid = (w as f32) * 0.5;
            let half = ((house_r - house_l) as f32 * 0.56) * frac;
            if (x as f32) >= mid - half && (x as f32) <= mid + half {
                return if sun { image::Rgba([201, 70, 56, 255]) } else { image::Rgba([168, 86, 72, 255]) };
            }
        }
        if y < horizon {
            if sun { image::Rgba([83, 138, 216, 255]) } else { image::Rgba([122, 166, 224, 255]) }
        } else if sun {
            image::Rgba([72, 132, 55, 255])
        } else {
            image::Rgba([94, 148, 73, 255])
        }
    });
    let mut buf = std::io::Cursor::new(Vec::new());
    let _ = img.write_to(&mut buf, image::ImageFormat::Png);
    buf.into_inner()
}

pub(crate) fn grid_scene(s: &mut State, mode: model::ViewMode) {
    showcase::main_scene(s);
    s.transfers.clear();
    s.settings.pane_layout = settings::PaneLayout::One;
    let dir = std::env::temp_dir().join("openexplorer-grid-scene");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(dir.join("Plantas"));
    let _ = std::fs::create_dir_all(dir.join("Contratos"));
    let _ = std::fs::write(dir.join("retrato_fachada.png"), scene_png_bytes(160, 220, false));
    let _ = std::fs::write(dir.join("panoramica_lote.png"), scene_png_bytes(280, 156, true));
    let _ = std::fs::write(dir.join("fachada_v2.png"), scene_png_bytes(220, 165, true));
    let _ = std::fs::write(
        dir.join("planta_corte.svg"),
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200"><rect width="200" height="200" fill="#eef4fb"/><rect x="28" y="36" width="144" height="128" fill="none" stroke="#2563eb" stroke-width="6"/><line x1="28" y1="100" x2="172" y2="100" stroke="#2563eb" stroke-width="4"/></svg>"##,
    );
    let _ = std::fs::write(dir.join("Orçamento_revisado.pdf"), b"%PDF-1.4\n");
    let _ = std::fs::write(dir.join("notas_obra.txt"), b"Checklist da obra\n");
    let _ = std::fs::write(dir.join("visita_obra.mp4"), include_bytes!("../../tests/data/clip.mp4"));

    let ago = |hours: u64| Some(SystemTime::now() - std::time::Duration::from_secs(hours * 3600));
    let item = |name: &str, is_dir: bool, hours: u64| -> Entry {
        let path = dir.join(name);
        let size = (!is_dir).then(|| std::fs::metadata(&path).map(|m| m.len()).unwrap_or(1024));
        Entry {
            id: name.into(),
            name: name.into(),
            is_dir,
            size,
            modified: ago(hours),
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    };
    let entries = vec![
        item("Contratos", true, 48),
        item("Plantas", true, 20),
        item("fachada_v2.png", false, 1),
        item("Orçamento_revisado.pdf", false, 6),
        item("notas_obra.txt", false, 8),
        item("panoramica_lote.png", false, 2),
        item("planta_corte.svg", false, 4),
        item("retrato_fachada.png", false, 3),
        item("visita_obra.mp4", false, 5),
    ];
    s.panes[0].go(Location::Local(dir));
    s.panes[0].set_entries(Ok(entries));
    s.panes[0].view_mode = mode;
    s.panes[0].selected = ["panoramica_lote.png".to_string()].into();
    s.panes[0].free = Some(684_500_000_000);
}

pub(crate) fn compare_images_scene(s: &mut State, swipe: bool) {
    showcase::main_scene(s);
    s.transfers.clear();
    let left_bytes: Arc<[u8]> = Arc::from(scene_png_bytes(480, 320, false));
    let right_bytes: Arc<[u8]> = Arc::from(scene_png_bytes(480, 320, true));
    let mut left = compare::CompareSide::new(
        "fachada_v1.png".into(),
        r"D:\Projetos\Casa Jardins".into(),
        Some(left_bytes.len() as u64),
        compare::CompareRef::Mock { bytes: left_bytes },
    );
    let mut right = compare::CompareSide::new(
        "fachada_v2.png".into(),
        r"Meu Drive\Projetos\Casa Jardins".into(),
        Some(right_bytes.len() as u64),
        compare::CompareRef::Mock { bytes: right_bytes },
    );
    left.dimensions = Some([480, 320]);
    right.dimensions = Some([480, 320]);
    let mut modal = compare::CompareModal::new(
        1,
        compare::ComparePair { kind: compare::CompareKind::Image, left, right },
    );
    if swipe {
        modal.set_image_mode(compare::ImageCompareMode::Swipe);
        modal.set_split(0.5);
    }
    s.compare = Some(modal);
}

pub(crate) fn compare_images_zoomed_scene(s: &mut State) {
    compare_images_scene(s, false);
    if let Some(cmp) = &mut s.compare {
        cmp.image_zoom.measure([440.0, 440.0], [0.0; 4], [480.0, 320.0]);
        let mut tx = Tx::default();
        cmp.image_zoom.zoom.set_reduced_motion(true);
        cmp.image_zoom.zoom_in(&mut tx);
    }
}

pub(crate) fn compare_text_scene(s: &mut State) {
    showcase::main_scene(s);
    s.transfers.clear();
    let before = "[transfers]\nuploads = 2\ndownloads = 4\nsegmented_downloads = false\n\n[ui]\ntheme = \"Light\"\n";
    let after = "[transfers]\nuploads = 4\ndownloads = 6\nsegmented_downloads = true\nsystem_notifications = true\n\n[ui]\ntheme = \"Light\"\n";
    let left = compare::CompareSide::new(
        "config_v1.toml".into(),
        r"D:\Projetos\Casa Jardins".into(),
        Some(before.len() as u64),
        compare::CompareRef::Mock { bytes: Arc::from(before.as_bytes()) },
    );
    let right = compare::CompareSide::new(
        "config_v2.toml".into(),
        r"Meu Drive\Projetos\Casa Jardins".into(),
        Some(after.len() as u64),
        compare::CompareRef::Mock { bytes: Arc::from(after.as_bytes()) },
    );
    let diff = rune_kit::diff::FileDiff::between_with(
        Some(left.display_label()),
        Some(right.display_label()),
        before,
        after,
        rune_kit::diff::DiffOptions::new(),
    );
    let mut modal = compare::CompareModal::new(
        1,
        compare::ComparePair { kind: compare::CompareKind::Text, left, right },
    );
    modal.apply_text_diff(diff, before.len() as u64, after.len() as u64);
    s.compare = Some(modal);
}

pub(crate) fn clash_compare_scene(s: &mut State) {
    showcase::conflict_scene(s);
    let dir = std::env::temp_dir().join("openexplorer-clash-compare-scene");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let src_path = dir.join("src_fachada.png");
    let dst_path = dir.join("dst_fachada.png");
    let src_bytes = scene_png_bytes(480, 320, true);
    let dst_bytes = scene_png_bytes(480, 320, false);
    let _ = std::fs::write(&src_path, &src_bytes);
    let _ = std::fs::write(&dst_path, &dst_bytes);
    if let Some(actions::Dialog::Conflict(prompt)) = &mut s.dialog {
        prompt.src.name = "fachada_render_final.png".into();
        prompt.src.kind = model::Kind::Image;
        prompt.src.size = Some(6_812_004);
        prompt.dst.name = "fachada_render_final.png".into();
        prompt.dst.kind = model::Kind::Image;
        prompt.dst.size = Some(6_502_110);
        prompt.renamed = "fachada_render_final (2).png".into();
        prompt.src_ref = Some(compare::CompareRef::Local(src_path));
        prompt.dst_ref = Some(compare::CompareRef::Local(dst_path));
    }
}

/// A folder of sample files in %TEMP% (a README, a Rust file, a spreadsheet as CSV, notes, a
/// picture, a 12-page manual and a PDF that needs a password), the left pane on it, and `name`
/// in the preview.
pub(crate) fn text_preview_scene(s: &mut State, name: &str) {
    let dir = std::env::temp_dir().join("openexplorer-text-preview-scene");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(dir.join("Plantas"));
    let readme = "# Orçamento de obra

Ferramenta de linha de comando que lê as planilhas de custos de uma obra e gera o orçamento em PDF, com os totais por etapa e por fornecedor. Funciona sem internet e não altera as planilhas originais.

## Instalação

Baixe o código e instale com o Cargo. Veja [as notas de versão](https://exemplo.com/orcamento-obra/notas) antes de atualizar.

```sh
# Precisa do Rust 1.80 ou mais novo
git clone https://exemplo.com/orcamento-obra.git
cd orcamento-obra
cargo install --path .
```

## Uso

- `orcamento gerar custos.csv` cria o orçamento em PDF na pasta atual.
- `orcamento conferir` lista os itens sem preço ou sem fornecedor.
- Use `--moeda EUR` para outra moeda; o padrão é o real.

## Comandos

| Comando | O que faz | Tempo médio |
|---|---|---|
| gerar | Cria o PDF do orçamento | 0,8 s |
| conferir | Lista itens incompletos | 0,1 s |
| exportar | Salva em CSV ou JSON | 0,3 s |

## Licença

Livre para uso pessoal e comercial. Veja o arquivo LICENSE.
";
    let code = "//! Budget lines read from a cost spreadsheet, summed by stage and by supplier.

use std::collections::BTreeMap;

use crate::money::Money;

/// One line of the cost spreadsheet.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub stage: String,
    pub supplier: Option<String>,
    pub quantity: f64,
    pub unit_price: Money,
}

impl Line {
    /// What this line costs: its quantity times its unit price.
    pub fn total(&self) -> Money {
        self.unit_price * self.quantity
    }
}

/// Lines with no supplier or no price: the report lists them first.
pub fn incomplete(lines: &[Line]) -> impl Iterator<Item = &Line> {
    lines.iter().filter(|l| l.supplier.is_none() || l.unit_price == Money::ZERO || l.quantity <= 0.0 || l.stage.trim().is_empty())
}

/// The totals of every stage, in the order the spreadsheet names them.
pub fn by_stage(lines: &[Line]) -> BTreeMap<&str, Money> {
    let mut totals = BTreeMap::new();
    for line in lines {
        *totals.entry(line.stage.as_str()).or_insert(Money::ZERO) += line.total();
    }
    totals
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_without_a_supplier_is_incomplete() {
        let line = Line { stage: \"Fundação\".into(), supplier: None, quantity: 2.0, unit_price: Money::reais(150) };
        assert_eq!(incomplete(&[line]).count(), 1);
    }
}
";
    let rich_md = "# Fluxo da arquitetura

Veja a referência da API em `https://exemplo.com/arquitetura/api` para os endpoints.

```mermaid
flowchart LR
    Cliente --> API[Gateway API]
    API --> Cache[(Cache local)]
    API --> Banco[(Banco principal)]
```

## Serviços

| Serviço | Endpoint principal | Responsável | Latência p95 | Observações técnicas |
|---|---|---|---|---|
| gateway-auth | https://auth.exemplo.com/v2/token | Plataforma | 18 ms | Assinatura Ed25519 verificada localmente |
| sync-worker | https://sync.exemplo.com/v1/deltas | Arquivos | 42 ms | Lote incremental com reenvio automático |
";
    let formulas_md = "# Fórmulas matemáticas

A identidade de Euler $e^{i\\pi} + 1 = 0$ relaciona as constantes fundamentais; preços como $12.50 e variáveis como $HOME ficam como texto.

## Integral gaussiana

```math
\\int_{-\\infty}^{\\infty} e^{-x^2}\\,dx = \\sqrt{\\pi}
```

## Fórmula quadrática e série

```latex
x = \\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}, \\qquad \\sum_{n=0}^{\\infty} \\frac{x^n}{n!} = e^x
```

Fim do resumo.
";
    let _ = std::fs::write(dir.join("README.md"), readme);
    let _ = std::fs::write(dir.join("Arquitetura.md"), rich_md);
    let _ = std::fs::write(dir.join("Formulas.md"), formulas_md);
    let _ = std::fs::write(dir.join("budget.rs"), code);
    let _ = std::fs::write(dir.join("custos.csv"), "etapa;fornecedor;quantidade;preço\nFundação;Concreta;12;150,00\n");
    let notes = "Reunião de obra, 28/11\n\nPresentes: cliente, arquiteta e mestre de obras.\n\n1. Fundação: o fornecedor de concreto subiu o preço em 8%. Pedir mais dois orçamentos antes de fechar e conferir se o prazo de entrega muda com a troca.\n2. Esquadrias: medidas conferidas na planta revisada.\n\tFalta a da janela do banheiro.\n3. Próxima reunião na sexta, às 9h.\n";
    let _ = std::fs::write(dir.join("notas da reunião.txt"), notes);
    let _ = std::fs::copy(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icon.png"), dir.join("logo.png"));
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let _ = std::fs::copy(data.join("manual.pdf"), dir.join("Manual do usuário.pdf"));
    let _ = std::fs::copy(data.join("3-pages-password.pdf"), dir.join("Contrato assinado.pdf"));
    switch(s, 0, Location::Local(dir));
    click(s, 0, name, Mods::default());
    preview::open(s, 0);
}

fn wav_from_pcm(rate: u32, samples: &[i16]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data as usize);
    wav.extend(b"RIFF");
    wav.extend((36 + data).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    // A PCM format chunk: 16 bytes, format 1, one channel, the rate, bytes a second, bytes a
    // sample, bits a sample.
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(rate.to_le_bytes());
    wav.extend((rate * 2).to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(data.to_le_bytes());
    for &sample in samples {
        wav.extend(sample.to_le_bytes());
    }
    wav
}

/// `seconds` of a 440 Hz tone as a WAV file: 16-bit mono at 22,050 Hz.
#[cfg(test)]
pub(crate) fn tone_wav(seconds: u32) -> Vec<u8> {
    const RATE: u32 = 22_050;
    let samples: Vec<i16> = (0..RATE * seconds)
        .map(|i| {
            let at = f64::from(i) / f64::from(RATE);
            ((at * 440.0 * std::f64::consts::TAU).sin() * 8000.0) as i16
        })
        .collect();
    wav_from_pcm(RATE, &samples)
}

/// `seconds` of a dynamically modulated WAV file (16-bit mono, 22,050 Hz) so the audio
/// preview waveform shows clear peaks and valleys.
pub(crate) fn modulated_wav(seconds: u32) -> Vec<u8> {
    const RATE: u32 = 22_050;
    let samples: Vec<i16> = (0..RATE * seconds)
        .map(|i| {
            let t = f64::from(i) / f64::from(RATE);
            let env = (0.18 + 0.82 * ((t * 2.7).sin().abs()) * (0.35 + 0.65 * (t * 8.5).cos().powi(2)))
                .clamp(0.0, 1.0);
            let carrier = (t * 330.0 * std::f64::consts::TAU).sin() * 0.65
                + (t * 660.0 * std::f64::consts::TAU).sin() * 0.35;
            (carrier * env * 24_000.0) as i16
        })
        .collect();
    wav_from_pcm(RATE, &samples)
}

/// A folder of sample files in %TEMP% (a 2-second video, a 2-second modulated audio clip, a
/// picture and notes), the left pane on it, and `name` in the preview (`setup` plays it).
pub(crate) fn media_preview_scene(s: &mut State, name: &str) {
    let dir = std::env::temp_dir().join("openexplorer-media-preview-scene");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let _ = std::fs::copy(data.join("clip.mp4"), dir.join("visita à obra.mp4"));
    let _ = std::fs::write(dir.join("gravação da reunião.wav"), modulated_wav(2));
    let _ = std::fs::copy(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icon.png"), dir.join("logo.png"));
    let _ = std::fs::write(dir.join("notas da reunião.txt"), "Reunião de obra, 28/11\n");
    switch(s, 0, Location::Local(dir));
    click(s, 0, name, Mods::default());
    preview::open(s, 0);
}

/// Opens Properties › Details for the sample video `visita à obra.mp4` (`--settle` waits for
/// off-UI-thread media metadata probing).
pub(crate) fn properties_media_scene(s: &mut State) {
    let dir = std::env::temp_dir().join("openexplorer-properties-media-scene");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let _ = std::fs::copy(data.join("clip.mp4"), dir.join("visita à obra.mp4"));
    let loc = Location::Local(dir);
    switch(s, 0, loc.clone());
    click(s, 0, "visita à obra.mp4", Mods::default());
    if let Some(item) = s.panes[0].entries.iter().find(|e| e.name == "visita à obra.mp4").cloned() {
        actions::properties_of(s, 0, loc, vec![item]);
        actions::props_tab(s, actions::PropTab::Details);
    }
}

