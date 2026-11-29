//! 메뉴막대(트레이) 아이콘 동기화 진행 애니메이션.
//!
//! 동기화(복사)가 하나라도 실행 중이면 기본 아이콘 테두리를 따라 도는
//! 밝은 호(spinner)를 그린 프레임을 순환 표시하고, 몇 바퀴마다 한 번 눈을 깜박인다.
//! 모두 끝나면 원래 아이콘으로 되돌린다.

use std::collections::HashSet;
use std::f32::consts::TAU;
use std::sync::Arc;
use std::time::Duration;

use tauri::image::Image;
use tokio::sync::{Notify, RwLock};

pub const MAIN_TRAY_ID: &str = "main";
/// spinner 한 바퀴의 프레임 수
pub const SPIN_FRAME_COUNT: usize = 12;
/// 깜박임 한 번 사이에 도는 바퀴 수
const SPINS_PER_BLINK: usize = 3;
pub const ACTIVITY_FRAME_COUNT: usize = SPIN_FRAME_COUNT * SPINS_PER_BLINK;
/// 사이클 끝 프레임들의 눈 뜸 정도(1.0 = 완전히 뜸, 0.0 = 감음)
const BLINK_OPENNESS: [f32; 5] = [0.5, 0.05, 0.0, 0.45, 0.85];
const FRAME_INTERVAL: Duration = Duration::from_millis(90);
/// 메뉴막대 아이콘은 실제로 18~22pt로 그려지므로 큰 원본은 축소해 프레임 메모리를 줄인다.
const MAX_FRAME_EDGE: u32 = 64;
const IDLE_TOOLTIP: &str = "SyncWatcher";
const ACTIVE_TOOLTIP: &str = "SyncWatcher — 동기화 중";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaFrame {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl RgbaFrame {
    fn image(&self) -> Image<'_> {
        Image::new(&self.rgba, self.width, self.height)
    }
}

/// 정수 배율 box filter로 `max_edge` 이하가 되도록 축소한다.
pub fn downscale_rgba(rgba: &[u8], width: u32, height: u32, max_edge: u32) -> RgbaFrame {
    let longest = width.max(height);
    let factor = if longest > max_edge {
        longest.div_ceil(max_edge)
    } else {
        1
    };
    if factor <= 1 || width == 0 || height == 0 {
        return RgbaFrame {
            rgba: rgba.to_vec(),
            width,
            height,
        };
    }

    let out_w = (width / factor).max(1);
    let out_h = (height / factor).max(1);
    let mut out = Vec::with_capacity((out_w * out_h * 4) as usize);
    for oy in 0..out_h {
        for ox in 0..out_w {
            let mut acc = [0u32; 4];
            let mut count = 0u32;
            for dy in 0..factor {
                for dx in 0..factor {
                    let x = ox * factor + dx;
                    let y = oy * factor + dy;
                    if x >= width || y >= height {
                        continue;
                    }
                    let idx = ((y * width + x) * 4) as usize;
                    let a = rgba[idx + 3] as u32;
                    // premultiplied 누적으로 투명 영역 가장자리 번짐 방지
                    acc[0] += rgba[idx] as u32 * a;
                    acc[1] += rgba[idx + 1] as u32 * a;
                    acc[2] += rgba[idx + 2] as u32 * a;
                    acc[3] += a;
                    count += 1;
                }
            }
            if acc[3] == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                out.push((acc[0] / acc[3]) as u8);
                out.push((acc[1] / acc[3]) as u8);
                out.push((acc[2] / acc[3]) as u8);
                out.push((acc[3] / count.max(1)) as u8);
            }
        }
    }
    RgbaFrame {
        rgba: out,
        width: out_w,
        height: out_h,
    }
}

/// 사이클 내 `index` 프레임의 눈 뜸 정도. 마지막 몇 프레임에서 깜박인다.
pub fn blink_openness(index: usize, frame_count: usize) -> f32 {
    let blink_start = frame_count.saturating_sub(BLINK_OPENNESS.len());
    if index < blink_start {
        1.0
    } else {
        BLINK_OPENNESS
            .get(index - blink_start)
            .copied()
            .unwrap_or(1.0)
    }
}

/// 기본 아이콘 위에 회전하는 호를 그리고, 사이클 끝에 눈을 깜박이는 프레임들을 만든다.
pub fn build_activity_frames(base: &RgbaFrame, frame_count: usize) -> Vec<RgbaFrame> {
    (0..frame_count)
        .map(|i| {
            let phase = (i % SPIN_FRAME_COUNT) as f32 / SPIN_FRAME_COUNT as f32;
            let eyelids = render_eyelids(base, blink_openness(i, frame_count));
            render_activity_frame(&eyelids, phase)
        })
        .collect()
}

/// 테두리 안쪽(홍채 영역)을 위아래 눈꺼풀로 덮는다. `openness`가 1.0이면 원본 그대로.
fn render_eyelids(base: &RgbaFrame, openness: f32) -> RgbaFrame {
    if openness >= 1.0 {
        return base.clone();
    }
    let w = base.width as f32;
    let h = base.height as f32;
    let cx = w / 2.0;
    let cy = h / 2.0;
    let radius = w.min(h) / 2.0;
    let iris_radius = radius * 0.87;

    // 눈꺼풀 색: 12시 방향 어두운 테두리 색을 그대로 쓴다.
    let lid_x = (cx as u32).min(base.width.saturating_sub(1));
    let lid_y = ((cy - radius * 0.9).max(0.0) as u32).min(base.height.saturating_sub(1));
    let lid_idx = ((lid_y * base.width + lid_x) * 4) as usize;
    let lid = [
        base.rgba[lid_idx],
        base.rgba[lid_idx + 1],
        base.rgba[lid_idx + 2],
    ];

    let mut rgba = base.rgba.clone();
    for y in 0..base.height {
        for x in 0..base.width {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            if dx * dx + dy * dy > iris_radius * iris_radius {
                continue;
            }
            // 눈 틈은 가로 반지름 iris_radius, 세로 반지름 openness*iris_radius 인 타원
            let half_open = openness.max(0.0)
                * iris_radius
                * (1.0 - (dx / iris_radius).powi(2)).max(0.0).sqrt();
            let cover = (dy.abs() - half_open + 0.5).clamp(0.0, 1.0);
            if cover <= 0.0 {
                continue;
            }
            let idx = ((y * base.width + x) * 4) as usize;
            for c in 0..3 {
                let src = rgba[idx + c] as f32;
                rgba[idx + c] = (lid[c] as f32 * cover + src * (1.0 - cover)).round() as u8;
            }
            rgba[idx + 3] = rgba[idx + 3].max((cover * 255.0).round() as u8);
        }
    }

    RgbaFrame {
        rgba,
        width: base.width,
        height: base.height,
    }
}

fn render_activity_frame(base: &RgbaFrame, phase: f32) -> RgbaFrame {
    let w = base.width as f32;
    let h = base.height as f32;
    let cx = w / 2.0;
    let cy = h / 2.0;
    let radius = w.min(h) / 2.0;
    let band_outer = radius * 0.98;
    let band_inner = radius * 0.78;
    let head = phase * TAU;
    // 호 길이(라디안): 머리에서 꼬리로 갈수록 투명해지는 comet tail
    let tail_len = TAU * 0.45;

    let mut rgba = base.rgba.clone();
    for y in 0..base.height {
        for x in 0..base.width {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist < band_inner - 1.0 || dist > band_outer + 1.0 {
                continue;
            }
            // 밴드 가장자리 1px 안티에일리어싱
            let edge = (dist - (band_inner - 1.0))
                .min((band_outer + 1.0) - dist)
                .clamp(0.0, 1.0);

            // 화면 좌표(y 아래쪽)에서 12시 방향 기준 시계 방향 각도
            let angle = dx.atan2(-dy).rem_euclid(TAU);
            let behind = (head - angle).rem_euclid(TAU);
            if behind > tail_len {
                continue;
            }
            let strength = (1.0 - behind / tail_len).powf(1.6) * edge;
            if strength <= 0.0 {
                continue;
            }

            let idx = ((y * base.width + x) * 4) as usize;
            let src_a = rgba[idx + 3] as f32 / 255.0;
            let out_a = strength + src_a * (1.0 - strength);
            if out_a <= 0.0 {
                continue;
            }
            for c in 0..3 {
                let src = rgba[idx + c] as f32 / 255.0;
                let blended = (1.0 * strength + src * src_a * (1.0 - strength)) / out_a;
                rgba[idx + c] = (blended * 255.0).round().clamp(0.0, 255.0) as u8;
            }
            rgba[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    RgbaFrame {
        rgba,
        width: base.width,
        height: base.height,
    }
}

/// 동기화 슬롯 획득 시 `wakeup`이 울리면 `syncing_tasks`가 빌 때까지 트레이 아이콘을 애니메이션한다.
pub fn spawn_tray_activity_animator<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    base_icon: Image<'static>,
    syncing_tasks: Arc<RwLock<HashSet<String>>>,
    wakeup: Arc<Notify>,
) {
    let base = downscale_rgba(
        base_icon.rgba(),
        base_icon.width(),
        base_icon.height(),
        MAX_FRAME_EDGE,
    );
    let frames = build_activity_frames(&base, ACTIVITY_FRAME_COUNT);

    tauri::async_runtime::spawn(async move {
        loop {
            wakeup.notified().await;
            if syncing_tasks.read().await.is_empty() {
                continue;
            }
            let Some(tray) = app.tray_by_id(MAIN_TRAY_ID) else {
                continue;
            };
            let _ = tray.set_tooltip(Some(ACTIVE_TOOLTIP));

            let mut index = 0usize;
            loop {
                let _ = tray.set_icon(Some(frames[index].image()));
                index = (index + 1) % frames.len();
                tokio::time::sleep(FRAME_INTERVAL).await;
                if syncing_tasks.read().await.is_empty() {
                    break;
                }
            }

            let _ = tray.set_icon(Some(base_icon.clone()));
            let _ = tray.set_tooltip(Some(IDLE_TOOLTIP));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(width: u32, height: u32, px: [u8; 4]) -> RgbaFrame {
        RgbaFrame {
            rgba: px.repeat((width * height) as usize),
            width,
            height,
        }
    }

    fn pixel(frame: &RgbaFrame, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * frame.width + x) * 4) as usize;
        [
            frame.rgba[i],
            frame.rgba[i + 1],
            frame.rgba[i + 2],
            frame.rgba[i + 3],
        ]
    }

    #[test]
    fn downscale_limits_longest_edge() {
        let base = solid(512, 512, [10, 20, 30, 255]);
        let out = downscale_rgba(&base.rgba, 512, 512, 64);
        assert_eq!((out.width, out.height), (64, 64));
        assert_eq!(pixel(&out, 10, 10), [10, 20, 30, 255]);
    }

    #[test]
    fn downscale_keeps_small_icons() {
        let base = solid(32, 32, [1, 2, 3, 4]);
        let out = downscale_rgba(&base.rgba, 32, 32, 64);
        assert_eq!(out, base);
    }

    #[test]
    fn frames_keep_size_and_differ_from_each_other() {
        let base = solid(64, 64, [0, 0, 0, 255]);
        let frames = build_activity_frames(&base, ACTIVITY_FRAME_COUNT);
        assert_eq!(frames.len(), ACTIVITY_FRAME_COUNT);
        for frame in &frames {
            assert_eq!((frame.width, frame.height), (64, 64));
            assert_ne!(frame.rgba, base.rgba);
        }
        assert_ne!(frames[0].rgba, frames[SPIN_FRAME_COUNT / 2].rgba);
    }

    #[test]
    fn blink_happens_once_at_end_of_cycle() {
        let closed: Vec<usize> = (0..ACTIVITY_FRAME_COUNT)
            .filter(|&i| blink_openness(i, ACTIVITY_FRAME_COUNT) < 1.0)
            .collect();
        assert_eq!(closed.len(), BLINK_OPENNESS.len());
        assert_eq!(*closed.last().unwrap(), ACTIVITY_FRAME_COUNT - 1);
        assert!(closed
            .iter()
            .any(|&i| blink_openness(i, ACTIVITY_FRAME_COUNT) == 0.0));
    }

    #[test]
    fn closed_eyelids_cover_center_with_rim_color() {
        // 테두리는 어둡고(10) 안쪽은 밝은(200) 눈
        let mut base = solid(64, 64, [200, 200, 200, 255]);
        for y in 0..64u32 {
            for x in 0..64u32 {
                let dx = x as f32 + 0.5 - 32.0;
                let dy = y as f32 + 0.5 - 32.0;
                if (dx * dx + dy * dy).sqrt() > 26.0 {
                    let i = ((y * 64 + x) * 4) as usize;
                    base.rgba[i..i + 3].copy_from_slice(&[10, 10, 10]);
                }
            }
        }
        let open = render_eyelids(&base, 1.0);
        assert_eq!(open, base);

        let closed = render_eyelids(&base, 0.0);
        assert_eq!(pixel(&closed, 32, 20), [10, 10, 10, 255]);
        assert_eq!(pixel(&closed, 32, 44), [10, 10, 10, 255]);

        let half = render_eyelids(&base, 0.5);
        assert_eq!(pixel(&half, 32, 32), [200, 200, 200, 255]);
        assert_eq!(pixel(&half, 32, 10), [10, 10, 10, 255]);
    }

    #[test]
    fn frame_highlights_rim_only_and_leaves_center_untouched() {
        let base = solid(64, 64, [0, 0, 0, 255]);
        // phase 0.25 → 머리가 3시 방향
        let frame = render_activity_frame(&base, 0.25);
        assert_eq!(pixel(&frame, 32, 32), [0, 0, 0, 255]);
        let rim = pixel(&frame, 58, 28);
        assert!(rim[0] > 200, "rim near head should be bright: {rim:?}");
        // 머리 앞(6시 방향)은 꼬리 범위 밖이라 그대로
        assert_eq!(pixel(&frame, 32, 59), [0, 0, 0, 255]);
    }
}
