//! 깃털 글자 선명도 비교 (egui)
//!
//! 깃털 런처를 웹뷰 없이(egui) 다시 만들면 글자가 어떻게 보일지 미리 확인하는 도구.
//! 런처 목록 한 줄을 글꼴·그리기 방식(힌팅)별로 나란히 그림 → 옆에 띄운 깃털 런처(웹뷰·나눔고딕)와 비교.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::sync::Arc;

use eframe::egui;
use egui::epaint::text::{FontTweak, HintingTarget, SmoothHinting};
use egui::epaint::FontColorTransferFunction;
use egui::{
    Align, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame, Layout,
    Margin, RichText, Stroke, Vec2,
};

static NANUM: &[u8] = include_bytes!("../fonts/NanumGothic-sub.ttf");
static NANUM_B: &[u8] = include_bytes!("../fonts/NanumGothicBold-sub.ttf");
static PT: &[u8] = include_bytes!("../fonts/Pretendard-Regular.otf");
static PT_SB: &[u8] = include_bytes!("../fonts/Pretendard-SemiBold.otf");
static PAPERLOGY: &[u8] = include_bytes!("../fonts/Paperlogy-6SemiBold.ttf");

/// 비교할 글꼴·그리기 방식
struct Variant {
    name: &'static str,
    note: &'static str,
    key: &'static str,
}

const VARIANTS: [Variant; 7] = [
    Variant { name: "① 나눔고딕 · egui 기본 힌팅", note: "B안을 그대로 만들면 이렇게 보임", key: "v1" },
    Variant { name: "② 나눔고딕 · 또렷하게", note: "세로·가로 획을 화면 칸에 더 붙임, 글자 칸 맞춤", key: "v2" },
    Variant { name: "③ 나눔고딕 · 가볍게", note: "세로 방향만 칸에 맞춤(모양 보존)", key: "v3" },
    Variant { name: "④ 나눔고딕 · 가장 강하게", note: "흑백 글자용 힌팅을 그대로 씀", key: "v4" },
    Variant { name: "⑤ 나눔고딕 · 힌팅 끔", note: "글꼴 모양 그대로(칸 맞춤 없음)", key: "v5" },
    Variant { name: "⑥ 프리텐다드 · 깃털파인더 지금 방식", note: "힌팅 정보가 없는 글꼴 — 지금 깃털파인더 글자", key: "v6" },
    Variant { name: "⑦ 맑은 고딕 · 윈도 기본 글꼴", note: "참고용(윈도에 들어 있는 글꼴)", key: "v7" },
];

fn tweak(hinting: Option<bool>, target: HintingTarget, subpixel: Option<bool>) -> FontTweak {
    FontTweak { hinting, hinting_target: target, subpixel_binning: subpixel, ..Default::default() }
}

fn smooth(light: bool, symmetric_rendering: bool, preserve_linear_metrics: bool) -> HintingTarget {
    HintingTarget::Smooth(SmoothHinting { light, symmetric_rendering, preserve_linear_metrics })
}

fn read_system_font(file: &str) -> Option<Vec<u8>> {
    let win = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    std::fs::read(format!("{win}\\Fonts\\{file}")).ok()
}

/// 글꼴 넣기 — 번호마다 본문(body·v1)·굵게(bold·v1) 글꼴 묶음을 따로 둠
fn install_fonts(ctx: &egui::Context) -> bool {
    let mut fd = FontDefinitions::empty();
    let mut put = |key: String, bytes: Option<FontData>| {
        if let Some(b) = bytes {
            fd.font_data.insert(key, Arc::new(b));
        }
    };
    let nan = |t: FontTweak| Some(FontData::from_static(NANUM).tweak(t));
    let nan_b = |t: FontTweak| Some(FontData::from_static(NANUM_B).tweak(t));
    let base = tweak(None, HintingTarget::default(), None);
    let crisp = tweak(Some(true), smooth(false, false, false), Some(false));
    let light = tweak(Some(true), smooth(true, true, true), None);
    let mono = tweak(Some(true), HintingTarget::Mono, Some(false));
    let off = tweak(Some(false), HintingTarget::default(), None);
    put("v1-r".into(), nan(base.clone()));
    put("v1-b".into(), nan_b(base.clone()));
    put("v2-r".into(), nan(crisp.clone()));
    put("v2-b".into(), nan_b(crisp));
    put("v3-r".into(), nan(light.clone()));
    put("v3-b".into(), nan_b(light));
    put("v4-r".into(), nan(mono.clone()));
    put("v4-b".into(), nan_b(mono));
    put("v5-r".into(), nan(off.clone()));
    put("v5-b".into(), nan_b(off));
    put("v6-r".into(), Some(FontData::from_static(PT)));
    put("v6-b".into(), Some(FontData::from_static(PT_SB)));
    let malgun = read_system_font("malgun.ttf");
    let has_malgun = malgun.is_some();
    put("v7-r".into(), malgun.map(FontData::from_owned));
    put("v7-b".into(), read_system_font("malgunbd.ttf").map(FontData::from_owned));
    put("paperlogy".into(), Some(FontData::from_static(PAPERLOGY)));
    put("ui".into(), Some(FontData::from_static(NANUM)));
    put("ui-b".into(), Some(FontData::from_static(NANUM_B)));

    let have = |k: &str| fd.font_data.contains_key(k);
    let mut families: Vec<(FontFamily, Vec<String>)> = Vec::new();
    for v in VARIANTS.iter() {
        let r = format!("{}-r", v.key);
        let b = format!("{}-b", v.key);
        if !have(&r) {
            continue;
        }
        let mut body = vec![r.clone(), "ui".to_string()];
        let mut bold = if have(&b) { vec![b, r] } else { vec![r] };
        bold.push("ui-b".into());
        body.dedup();
        families.push((FontFamily::Name(format!("{}-body", v.key).into()), body));
        families.push((FontFamily::Name(format!("{}-bold", v.key).into()), bold));
    }
    families.push((FontFamily::Name("title".into()), vec!["paperlogy".into(), "ui-b".into()]));
    families.push((FontFamily::Proportional, vec!["ui".into()]));
    families.push((FontFamily::Name("ui-bold".into()), vec!["ui-b".into(), "ui".into()]));
    families.push((FontFamily::Monospace, vec!["ui".into()]));
    for (f, list) in families {
        fd.families.insert(f, list);
    }
    ctx.set_fonts(fd);
    has_malgun
}

#[derive(Clone, Copy)]
struct Pal {
    bg: Color32,
    panel: Color32,
    ink: Color32,
    mute: Color32,
    line: Color32,
    soft: Color32,
    blue: Color32,
    blueink: Color32,
    coral: Color32,
    coralbg: Color32,
    ok: Color32,
    okbg: Color32,
}

fn hex(s: &str) -> Color32 {
    let v = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0);
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// 깃털 런처와 같은 색
fn pal(dark: bool) -> Pal {
    if dark {
        Pal {
            bg: hex("#0b1022"),
            panel: hex("#141d3a"),
            ink: hex("#e8edf8"),
            mute: hex("#9ba7c0"),
            line: hex("#26314f"),
            soft: hex("#1a2446"),
            blue: hex("#7ea2ff"),
            blueink: hex("#0b1022"),
            coral: hex("#ff8a66"),
            coralbg: hex("#3a1d16"),
            ok: hex("#5fd394"),
            okbg: hex("#123222"),
        }
    } else {
        Pal {
            bg: hex("#f3f6fd"),
            panel: hex("#ffffff"),
            ink: hex("#121826"),
            mute: hex("#5d6679"),
            line: hex("#e2e8f3"),
            soft: hex("#eef3ff"),
            blue: hex("#2f62f5"),
            blueink: hex("#ffffff"),
            coral: hex("#e8552b"),
            coralbg: hex("#fff0ea"),
            ok: hex("#18864b"),
            okbg: hex("#e8f7ee"),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Ink {
    Normal,
    Darker,
    Darkest,
}

struct App {
    dark: bool,
    ink: Ink,
    has_malgun: bool,
    applied: Option<(bool, Ink)>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let has_malgun = install_fonts(&cc.egui_ctx);
        // 시험용: --dark 어두운 화면, --ink2 조금 진하게, --ink3 진하게
        let args: Vec<String> = std::env::args().collect();
        let dark = args.iter().any(|a| a == "--dark");
        let ink = if args.iter().any(|a| a == "--ink2") {
            Ink::Darker
        } else if args.iter().any(|a| a == "--ink3") || dark {
            Ink::Darkest
        } else {
            Ink::Normal
        };
        App { dark, ink, has_malgun, applied: None }
    }

    fn apply_style(&mut self, ctx: &egui::Context) {
        if self.applied == Some((self.dark, self.ink)) {
            return;
        }
        self.applied = Some((self.dark, self.ink));
        let p = pal(self.dark);
        let mut v = if self.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        v.panel_fill = p.bg;
        v.window_fill = p.panel;
        v.override_text_color = Some(p.ink);
        v.text_options.color_transfer_function = match self.ink {
            Ink::Normal => FontColorTransferFunction::Off,
            Ink::Darker => FontColorTransferFunction::Gamma(0.75),
            Ink::Darkest => FontColorTransferFunction::TwoCoverageMinusCoverageSq,
        };
        ctx.set_visuals(v);
    }
}

fn fam(v: &Variant, bold: bool) -> FontFamily {
    FontFamily::Name(format!("{}-{}", v.key, if bold { "bold" } else { "body" }).into())
}

fn tag(ui: &mut egui::Ui, text: &str, font: FontId, fg: Color32, bg: Color32) {
    Frame::new().fill(bg).corner_radius(CornerRadius::same(7)).inner_margin(Margin::symmetric(8, 5)).show(ui, |ui| {
        ui.label(RichText::new(text).font(font).color(fg));
    });
}

/// 런처 목록 한 줄(깃털파인더)을 이 번호의 글꼴로 그림
fn sample_row(ui: &mut egui::Ui, v: &Variant, p: Pal) {
    let body = |size: f32| FontId::new(size, fam(v, false));
    let bold = |size: f32| FontId::new(size, fam(v, true));
    // 아이콘 60 · 간격 16 · 글 · 간격 16 · 단추(112 + 8 + 42) — 런처 목록과 같은 틀
    let inner_w = (ui.available_width() - 38.0).max(400.0);
    let text_w = inner_w - 60.0 - 16.0 - 16.0 - 162.0;
    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(CornerRadius::same(20))
        .inner_margin(Margin::symmetric(18, 16))
        .show(ui, |ui| {
            ui.set_width(inner_w);
            ui.horizontal_top(|ui| {
                // 아이콘 자리
                let (r, _) = ui.allocate_exact_size(Vec2::splat(60.0), egui::Sense::hover());
                ui.painter().rect_filled(r, CornerRadius::same(18), p.soft);
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "깃", FontId::new(26.0, FontFamily::Name("title".into())), p.blue);
                ui.add_space(16.0);
                ui.allocate_ui_with_layout(Vec2::new(text_w, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(text_w);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(RichText::new("깃털파인더").font(FontId::new(20.0, FontFamily::Name("title".into()))).color(p.ink));
                        tag(ui, "설치됨 v0.3.5", bold(12.5), p.mute, p.soft);
                        tag(ui, "최신 상태", bold(12.5), p.ok, p.okbg);
                    });
                    ui.add_space(2.0);
                    ui.label(RichText::new("치는 대로 바로 찾는 PC 검색기 · 5.4MB · 2026-12-09").font(body(14.0)).color(p.mute));
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 14.0;
                        for f in ["파일 이름 검색 순식간에", "문서·캡처 속 글자까지", "클라우드 드라이브도 검색"] {
                            ui.label(RichText::new(format!("· {f}")).font(body(13.5)).color(p.mute));
                        }
                    });
                    ui.add_space(6.0);
                    Frame::new().fill(p.coralbg).corner_radius(CornerRadius::same(10)).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("v0.3.5에서 바뀐 점").font(bold(13.5)).color(p.coral));
                            ui.label(
                                RichText::new("'최근에 고친 문서'에 내가 고친 것·다른 사람이 고친 것을 각각 보일지 고름 (기본: 내 것만)")
                                    .font(body(13.5))
                                    .color(p.ink),
                            );
                        });
                    });
                    ui.add_space(6.0);
                    ui.label(RichText::new("기술지주 팀원이 깃털x PC 프로그램을 골라 설치·업데이트하는 런처 — 본문 15px").font(body(15.0)).color(p.ink));
                    ui.label(RichText::new("설치 파일은 받은 뒤 검증값(SHA-256)을 확인하고 설치함 · 1시간마다 새 버전 확인 — 12.5px").font(body(12.5)).color(p.mute));
                });
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    let more = egui::Button::new(RichText::new("⋯").font(bold(20.0)).color(p.mute))
                        .fill(p.panel)
                        .stroke(Stroke::new(1.0, p.line))
                        .corner_radius(CornerRadius::same(12))
                        .min_size(Vec2::splat(42.0));
                    ui.add(more);
                    let run = egui::Button::new(RichText::new("▶ 실행").font(bold(15.0)).color(p.blueink))
                        .fill(p.blue)
                        .corner_radius(CornerRadius::same(12))
                        .min_size(Vec2::new(112.0, 42.0));
                    ui.add(run);
                });
            });
        });
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.apply_style(&ctx);
        let p = pal(self.dark);
        let ui_font = |size: f32| FontId::new(size, FontFamily::Proportional);
        let ui_bold = |size: f32| FontId::new(size, FontFamily::Name("ui-bold".into()));
        egui::Panel::top("head").frame(Frame::NONE.fill(p.panel).inner_margin(Margin::symmetric(20, 14))).show(ui, |ui| {
            ui.label(RichText::new("깃털 글자 선명도 비교 — egui로 그린 깃털 런처").font(FontId::new(22.0, FontFamily::Name("title".into()))).color(p.ink));
            ui.add_space(4.0);
            ui.label(
                RichText::new("옆에 깃털 런처(v0.4.0, 웹뷰·나눔고딕)를 띄워 놓고, 가장 또렷하고 읽기 편한 번호를 골라 주세요. 웹뷰 없이 다시 만들 때 그 방식으로 그림.")
                    .font(ui_font(14.0))
                    .color(p.mute),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("화면 배율 {:.0}%", ctx.pixels_per_point() * 100.0)).font(ui_bold(13.0)).color(p.mute));
                ui.add_space(12.0);
                ui.label(RichText::new("화면").font(ui_bold(13.0)).color(p.mute));
                if ui.selectable_label(!self.dark, RichText::new("밝게").font(ui_font(13.0))).clicked() && self.dark {
                    self.dark = false;
                    self.ink = Ink::Normal;
                }
                if ui.selectable_label(self.dark, RichText::new("어둡게").font(ui_font(13.0))).clicked() && !self.dark {
                    self.dark = true;
                    self.ink = Ink::Darkest;
                }
                ui.add_space(12.0);
                ui.label(RichText::new("글자 진하기").font(ui_bold(13.0)).color(p.mute));
                for (k, label) in [(Ink::Normal, "보통"), (Ink::Darker, "조금 진하게"), (Ink::Darkest, "진하게")] {
                    if ui.selectable_label(self.ink == k, RichText::new(label).font(ui_font(13.0))).clicked() {
                        self.ink = k;
                    }
                }
            });
        });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            ui.painter().rect_filled(ui.max_rect(), 0, p.bg);
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                Frame::NONE.inner_margin(Margin::symmetric(24, 12)).show(ui, |ui| {
                    for v in VARIANTS.iter() {
                        if v.key == "v7" && !self.has_malgun {
                            continue;
                        }
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(v.name).font(ui_bold(14.0)).color(p.coral));
                            ui.label(RichText::new(v.note).font(ui_font(12.5)).color(p.mute));
                        });
                        ui.add_space(4.0);
                        sample_row(ui, v, p);
                        ui.add_space(16.0);
                    }
                });
            });
        });
    }
}

fn main() -> eframe::Result {
    // 시험용: --h=1900 처럼 창 높이를 정함
    let h = std::env::args().find_map(|a| a.strip_prefix("--h=").and_then(|v| v.parse::<f32>().ok())).unwrap_or(900.0);
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("깃털 글자 선명도 비교 (egui)")
            .with_inner_size([1000.0, h])
            .with_min_inner_size([720.0, 500.0]),
        centered: true,
        ..Default::default()
    };
    eframe::run_native("깃털 글자 선명도 비교", opts, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
