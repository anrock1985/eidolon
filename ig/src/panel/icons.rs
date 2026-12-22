//! Значки рисуются в системных кнопках. Текст ресурса остаётся именем для средств доступности.
use super::super::{artwork, profession, Badge, BarLayout, IconColumn, Marker, LEADER, UNKNOWN};
use super::{ADD, LOGS, PAUSE, SETTINGS, START, STOP, TOOLS};
use windows_sys::core::w;
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED, TOOLTIPS_CLASSW, TTF_IDISHWND,
    TTF_SUBCLASS, TTM_ADDTOOLW, TTS_ALWAYSTIP, TTTOOLINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const BUTTONS: [i32; 7] = [ADD, START, PAUSE, STOP, SETTINGS, TOOLS, LOGS];

pub(super) unsafe fn hints(window: HWND) {
    let tips = CreateWindowExW(
        WS_EX_TOPMOST,
        TOOLTIPS_CLASSW,
        std::ptr::null(),
        WS_POPUP | TTS_ALWAYSTIP,
        0,
        0,
        0,
        0,
        window,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        std::ptr::null(),
    );
    if tips.is_null() {
        return;
    }
    for id in BUTTONS {
        let text = match id {
            ADD => w!("Добавить персонажа"),
            START => w!("Войти в мир"),
            PAUSE => w!("Пауза / продолжить"),
            STOP => w!("Остановить бота"),
            SETTINGS => w!("Настройки"),
            TOOLS => w!("Сценарии"),
            LOGS => w!("Открыть папку журналов"),
            _ => continue,
        };
        let tool = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_IDISHWND | TTF_SUBCLASS,
            hwnd: window,
            uId: GetDlgItem(window, id) as usize,
            lpszText: text.cast_mut(),
            ..Default::default()
        };
        SendMessageW(tips, TTM_ADDTOOLW, 0, std::ptr::from_ref(&tool) as isize);
    }
}

unsafe fn glyph(dc: HDC, mut rect: RECT, symbol: u16, color: u32) {
    let height = rect.bottom - rect.top;
    let font = CreateFontW(
        -(height / 2 + 1),
        0,
        0,
        0,
        400,
        0,
        0,
        0,
        1,
        0,
        0,
        5,
        0,
        w!("Segoe MDL2 Assets"),
    );
    let old = SelectObject(dc, font);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, color);
    DrawTextW(
        dc,
        &symbol,
        1,
        &mut rect,
        DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
    );
    SelectObject(dc, old);
    DeleteObject(font);
}

pub(super) unsafe fn button(item: &DRAWITEMSTRUCT) -> bool {
    let symbol = match item.CtlID as i32 {
        ADD => 0xe710,
        START => 0xe768,
        PAUSE if GetWindowLongPtrW(item.hwndItem, GWLP_USERDATA) != 0 => 0xe768,
        PAUSE => 0xe769,
        STOP => 0xe71a,
        SETTINGS => 0xe713,
        TOOLS => 0xe8a5,
        LOGS => 0xe8b7,
        _ => return false,
    };
    let dc = item.hDC;
    let saved = SaveDC(dc);
    let disabled = item.itemState & ODS_DISABLED != 0;
    let pressed = item.itemState & ODS_SELECTED != 0;
    let (bg, fg) = if disabled {
        (super::PAPER, 0xaaa79f)
    } else if pressed {
        (0x76643b, 0xffffff)
    } else {
        (0xe2eee5, 0x5c5131)
    };
    SetDCBrushColor(dc, bg);
    FillRect(dc, &item.rcItem, GetStockObject(DC_BRUSH));
    glyph(dc, item.rcItem, symbol, fg);
    if item.itemState & ODS_FOCUS != 0 {
        DrawFocusRect(dc, &item.rcItem);
    }
    RestoreDC(dc, saved);
    true
}

// COLORREF хранит каналы в порядке 0x00BBGGRR.
unsafe fn draw_bars(dc: HDC, rect: &mut RECT, values: [u8; 3]) {
    let layout = BarLayout::new(rect.right - rect.left, rect.bottom - rect.top);
    let left = rect.left + layout.left;
    let right = rect.left + layout.right;
    let width = right - left;
    let mut top = rect.top + layout.top;
    let brush = GetStockObject(DC_BRUSH);
    for (value, color) in values.into_iter().zip([0x18b9ff, 0x2726e4, 0xff8a30]) {
        let bottom = top + layout.stripe;
        let mut band = RECT {
            left,
            top,
            right,
            bottom,
        };
        top = bottom + 1;
        if value == UNKNOWN {
            continue;
        }
        SetDCBrushColor(dc, 0xf6f8fa);
        FillRect(dc, &band, brush);
        if (1..=100).contains(&value) {
            band.right = left + ((width * i32::from(value) + 50) / 100).max(1);
            SetDCBrushColor(dc, color);
            FillRect(dc, &band, brush);
        }
    }
    rect.right = left;
}

// Полоса из девяти RGBA-значков 16 × 16, подготовленных из markers.svg.
const MARKERS: &[u8; 9 * 16 * 16 * 4] = include_bytes!("markers.rgba");

#[derive(Clone, Copy)]
enum Sprite {
    Online,
    Paused,
    Error,
    Offline,
    Pending,
    Guest,
    Skull,
    BrokenLink,
    Leader,
}

fn sprite_pixels(sprite: Sprite, background: u32, inactive: bool) -> [u32; 256] {
    let dim = inactive && !matches!(sprite, Sprite::Error);
    artwork::composite(background, |index| {
        let offset = ((index / 16 * 9 + sprite as usize) * 16 + index % 16) * 4;
        let mut rgba = std::array::from_fn(|channel| MARKERS[offset + channel]);
        if dim {
            rgba[3] = rgba[3].div_ceil(2);
        }
        rgba
    })
}

unsafe fn tile(dc: HDC, x: i32, y: i32, size: i32, pixels: &[u32; 256]) {
    let bitmap = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 16,
            biHeight: -16,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    SetStretchBltMode(dc, COLORONCOLOR);
    StretchDIBits(
        dc,
        x,
        y,
        size,
        size,
        0,
        0,
        16,
        16,
        pixels.as_ptr().cast(),
        &bitmap,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
}

pub(super) unsafe fn row(dc: HDC, rect: &mut RECT, data: u64, background: u32) {
    let [flags, cp, hp, mp, class_code, ..] = data.to_le_bytes();
    let badge = flags & (Badge::Skull as u8 | Badge::BrokenLink as u8);
    let marker = flags & !(LEADER | badge);
    if marker == Marker::Header as u8 {
        rect.left += 4;
        return;
    }
    draw_bars(dc, rect, [cp, hp, mp]);
    let column = IconColumn::new(rect.bottom - rect.top);
    let paint = |index, pixels: &[u32; 256]| {
        tile(
            dc,
            rect.left + column.left(index),
            rect.top + column.top,
            column.size,
            pixels,
        );
    };
    let status = match marker {
        m if m == Marker::Connected as u8 => Sprite::Online,
        m if m == Marker::Paused as u8 => Sprite::Paused,
        m if m == Marker::Failed as u8 => Sprite::Error,
        m if m == Marker::Pending as u8 => Sprite::Pending,
        m if m == Marker::Guest as u8 => Sprite::Guest,
        _ => Sprite::Offline,
    };
    let inactive = super::super::muted_name(flags);
    paint(0, &sprite_pixels(status, background, inactive));
    if let Some(class) = class_code
        .checked_sub(1)
        .and_then(|id| profession::find(id.into()))
    {
        let pixels = artwork::pixels(class_code - 1, background);
        paint(
            IconColumn::CLASS_SLOT,
            pixels.as_ref().unwrap_or(&class.pixels),
        );
    }
    if badge != 0 {
        let sprite = if badge == Badge::Skull as u8 {
            Sprite::Skull
        } else {
            Sprite::BrokenLink
        };
        paint(1, &sprite_pixels(sprite, background, inactive));
    }
    if flags & LEADER != 0 {
        paint(2, &sprite_pixels(Sprite::Leader, background, inactive));
    }
    rect.left += column.name_left();
}
