//! Окно каталога. В памяти только страница имён и выбранное изображение.
use super::{dialog, enable, get, message, send, set, wide, Control, RunLog};
use crate::assets::{self, Catalog, Item};
use crate::panel::profession;
use image::RgbaImage;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const FILTER: i32 = 200;
const LIST: i32 = 201;
const PREVIEW: i32 = 202;
const INFO: i32 = 203;
const CLASS: i32 = 204;
const APPLY: i32 = 205;
const PNG: i32 = 206;
const BACK: i32 = 207;
const NEXT: i32 = 208;
const PAGE: i32 = 209;

fn app() -> Result<PathBuf, String> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("Eidolon"))
        .ok_or_else(|| "ERR-IG-024: нет каталога пользователя.".into())
}

pub(super) fn import(
    root: &str,
    rebuild: bool,
    control: &Control,
    log: &RunLog,
) -> Result<(), String> {
    assets::import(Path::new(root), &app()?, rebuild, &control.stop, |line| {
        log.record(format_args!("event=asset_import text={line:?}"))?;
        control
            .output
            .send(format!("{line}\n"))
            .map_err(|_| "окно закрыто".to_owned())
    })
    .map_err(|e| format!("ERR-IG-039: {e}"))
}

pub(super) fn open(parent: HWND, root: &Path, log: &RunLog) -> Result<(), String> {
    let db =
        Catalog::open(&app()?, root).map_err(|e| format!("ERR-IG-039: нажмите «Импорт». {e}"))?;
    let state = RefCell::new(Gallery {
        db,
        items: Vec::new(),
        offset: 0,
        selected: None,
        log,
    });
    dialog(107, parent, procedure, &state)?;
    Ok(())
}

struct Gallery<'a> {
    db: Catalog,
    items: Vec<Item>,
    offset: usize,
    selected: Option<(usize, RgbaImage)>,
    log: &'a RunLog,
}

unsafe extern "system" fn procedure(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    if let Some(brush) = super::super::palette(msg, w, l) {
        return brush;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(window, GWLP_USERDATA, l);
    }
    let ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<Gallery<'_>>;
    if ptr.is_null() {
        return 0;
    }
    let Ok(mut view) = (*ptr).try_borrow_mut() else {
        return 0;
    };
    if msg == WM_DRAWITEM && w == PREVIEW as usize && l != 0 {
        draw(
            &*(l as *const DRAWITEMSTRUCT),
            view.selected.as_ref().map(|(_, image)| image),
        );
        return 1;
    }
    match view.handle(window, msg, (w & 0xffff) as i32, (w >> 16) as u32) {
        Ok(handled) => handled as isize,
        Err(e) => {
            let _ = view
                .log
                .record(format_args!("event=asset_gallery_error reason={e:?}"));
            message(window, &format!("ERR-IG-039: {e}"), MB_ICONERROR);
            if msg == WM_INITDIALOG {
                EndDialog(window, 0);
            }
            1
        }
    }
}

impl Gallery<'_> {
    fn handle(
        &mut self,
        window: HWND,
        msg: u32,
        id: i32,
        notification: u32,
    ) -> Result<bool, String> {
        match (msg, id, notification) {
            (WM_INITDIALOG, _, _) => {
                for code in 0..=118 {
                    if let Some(class) = profession::find(code) {
                        let name = wide(&format!("{code} · {}", class.name));
                        let row = send(window, CLASS, CB_ADDSTRING, 0, name.as_ptr() as isize);
                        if row < 0
                            || send(window, CLASS, CB_SETITEMDATA, row as usize, code as isize) < 0
                        {
                            return Err("Не удалось заполнить список профессий.".into());
                        }
                    }
                }
                send(window, LIST, LB_SETHORIZONTALEXTENT, 1400, 0);
                self.refresh(window)?;
            }
            (WM_COMMAND, FILTER, EN_CHANGE) => {
                self.offset = 0;
                self.refresh(window)?;
            }
            (WM_COMMAND, BACK | NEXT, 0) => {
                self.offset = if id == BACK {
                    self.offset.saturating_sub(100)
                } else {
                    self.offset + 100
                };
                self.refresh(window)?;
            }
            (WM_COMMAND, LIST, LBN_SELCHANGE) => self.select(window)?,
            (WM_COMMAND, CLASS, CBN_SELCHANGE) => self.buttons(window),
            (WM_COMMAND, APPLY | PNG, 0) => self.export(window, id == APPLY)?,
            (WM_CLOSE, _, _) | (WM_COMMAND, IDCANCEL, _) => unsafe {
                EndDialog(window, 1);
            },
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn refresh(&mut self, window: HWND) -> Result<(), String> {
        self.selected = None;
        self.buttons(window);
        send(window, LIST, LB_RESETCONTENT, 0, 0);
        self.items = self.db.search(&get(window, FILTER), self.offset)?;
        enable(window, BACK, self.offset > 0);
        enable(window, NEXT, self.items.len() > 100);
        self.items.truncate(100);
        for (index, item) in self.items.iter().enumerate() {
            let name = wide(&format!("{}  ·  {}", item.name, item.file));
            if send(window, LIST, LB_ADDSTRING, 0, name.as_ptr() as isize) != index as isize {
                return Err("Не удалось показать страницу текстур.".into());
            }
        }
        if !self.items.is_empty() {
            set(
                window,
                PAGE,
                &format!("{} – {}", self.offset + 1, self.offset + self.items.len()),
            );
            send(window, LIST, LB_SETCURSEL, 0, 0);
        } else {
            set(window, PAGE, "Нет совпадений");
        }
        self.select(window)
    }

    fn select(&mut self, window: HWND) -> Result<(), String> {
        let index = send(window, LIST, LB_GETCURSEL, 0, 0) as usize;
        self.selected = None;
        self.buttons(window);
        unsafe {
            InvalidateRect(GetDlgItem(window, PREVIEW), std::ptr::null(), 1);
        }
        set(window, INFO, "");
        if let Some(item) = self.items.get(index) {
            let image = self.db.image(item)?;
            set(
                window,
                INFO,
                &format!("{} × {}\r\n{}", item.width, item.height, item.name),
            );
            self.selected = Some((index, image));
            self.buttons(window);
        }
        Ok(())
    }

    fn buttons(&self, window: HWND) {
        enable(window, PNG, self.selected.is_some());
        let square = self
            .selected
            .as_ref()
            .is_some_and(|(_, image)| image.width() == image.height() && image.width() >= 16);
        enable(
            window,
            APPLY,
            square && send(window, CLASS, CB_GETCURSEL, 0, 0) >= 0,
        );
    }

    fn export(&self, window: HWND, assign: bool) -> Result<(), String> {
        let (index, image) = self.selected.as_ref().ok_or("Выберите изображение.")?;
        let item = &self.items[*index];
        let path = if assign {
            let row = send(window, CLASS, CB_GETCURSEL, 0, 0);
            let code = send(window, CLASS, CB_GETITEMDATA, row as usize, 0) as u32;
            let class = profession::find(code).ok_or("Выберите профессию.")?;
            if message(
                window,
                &format!("Назначить «{}» профессии {}?", item.name, class.name),
                MB_YESNO | MB_DEFBUTTON2,
            ) != IDYES
            {
                return Ok(());
            }
            let dir = app()?.join("icons/classes");
            assets::save_icon(&dir, code, image)?
        } else {
            assets::export(&app()?.join("exports"), item, image)?
        };
        self.log.record(format_args!(
            "event=asset_saved class_icon={assign} texture={:?} file={:?}",
            item.name, item.file
        ))?;
        message(
            window,
            &format!("Сохранено в {}", path.display()),
            MB_ICONINFORMATION,
        );
        Ok(())
    }
}

unsafe fn draw(item: &DRAWITEMSTRUCT, image: Option<&RgbaImage>) {
    let rect = item.rcItem;
    FillRect(item.hDC, &rect, GetSysColorBrush(COLOR_WINDOW));
    let Some(image) = image else {
        return;
    };
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        return;
    }
    let tile = image::imageops::resize(
        image,
        ((width as u64).min(height as u64 * image.width() as u64 / image.height() as u64)).max(1)
            as u32,
        ((height as u64).min(width as u64 * image.height() as u64 / image.width() as u64)).max(1)
            as u32,
        image::imageops::FilterType::Nearest,
    );
    let (w, h) = (tile.width() as i32, tile.height() as i32);
    let mut pixels = tile.into_raw();
    for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let bg = if (i % w as usize / 8 + i / w as usize / 8).is_multiple_of(2) {
            245
        } else {
            218
        };
        let alpha = u32::from(pixel[3]);
        for v in &mut pixel[..3] {
            *v = ((u32::from(*v) * alpha + bg * (255 - alpha) + 127) / 255) as u8;
        }
        pixel.swap(0, 2);
    }
    let bitmap = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    StretchDIBits(
        item.hDC,
        rect.left + (width - w) / 2,
        rect.top + (height - h) / 2,
        w,
        h,
        0,
        0,
        w,
        h,
        pixels.as_ptr().cast(),
        &bitmap,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
}
