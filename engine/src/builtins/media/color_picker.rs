//! Reads the colour of the pixel under the pointer and copies it as `#RRGGBB`. Hover over the colour, then press the key.
//! macOS asks once for Screen Recording permission (it is how other apps' pixels are read).
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "color-picker",
    name: "Pick screen colour",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Icon":"palette"})
}

fn press(_: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run())
}

/// What the scripts print must be exactly `#RRGGBB` before it reaches the clipboard.
fn hex(printed: &str) -> Result<&str> {
    let ok = printed.len() == 7
        && printed.starts_with('#')
        && printed[1..].chars().all(|c| c.is_ascii_hexdigit());
    if !ok {
        bail!("could not read the colour under the pointer");
    }
    Ok(printed)
}

#[cfg(target_os = "macos")]
const SCRIPT: &str = r#"
ObjC.import('AppKit'); ObjC.import('CoreGraphics');
const p = $.NSEvent.mouseLocation;
const top = $.NSScreen.screens.objectAtIndex(0).frame.size.height;
const image = $.CGWindowListCreateImage($.CGRectMake(p.x, top - p.y, 1, 1), 1, 0, 0);
const c = $.NSBitmapImageRep.alloc.initWithCGImage(image).colorAtXY(0, 0).colorUsingColorSpace($.NSColorSpace.sRGBColorSpace);
const h = v => ('0' + Math.round(v * 255).toString(16)).slice(-2).toUpperCase();
'#' + h(c.redComponent) + h(c.greenComponent) + h(c.blueComponent);
"#;

#[cfg(windows)]
const SCRIPT: &str = r#"
Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public class Px { [StructLayout(LayoutKind.Sequential)] public struct Pt { public int X; public int Y; } [DllImport("user32.dll")] public static extern bool GetCursorPos(out Pt p); [DllImport("user32.dll")] public static extern IntPtr GetDC(IntPtr w); [DllImport("user32.dll")] public static extern int ReleaseDC(IntPtr w, IntPtr dc); [DllImport("gdi32.dll")] public static extern uint GetPixel(IntPtr dc, int x, int y); }'
$p = New-Object Px+Pt
[Px]::GetCursorPos([ref]$p) | Out-Null
$dc = [Px]::GetDC([IntPtr]::Zero)
$c = [Px]::GetPixel($dc, $p.X, $p.Y)
[Px]::ReleaseDC([IntPtr]::Zero, $dc) | Out-Null
'#{0:X2}{1:X2}{2:X2}' -f ($c -band 255), (($c -shr 8) -band 255), (($c -shr 16) -band 255)
"#;

async fn read_color() -> Result<String> {
    let limit = std::time::Duration::from_secs(20);
    #[cfg(target_os = "macos")]
    {
        super::exec::osascript("JavaScript", SCRIPT, &[], limit).await
    }
    #[cfg(windows)]
    {
        super::exec::powershell(SCRIPT, &[], limit).await
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = limit;
        bail!("computer actions require macOS or Windows")
    }
}

async fn run() -> Result<()> {
    let printed = read_color().await?;
    super::exec::copy(hex(&printed)?).await
}

#[cfg(test)]
mod tests {
    use super::hex;

    #[test]
    fn only_a_six_digit_hex_colour_is_copied() {
        assert_eq!(hex("#1A2b3C").unwrap(), "#1A2b3C");
        for bad in [
            "",
            "1A2B3C",
            "#12345",
            "#GGGGGG",
            "#1A2B3C; rm -rf /",
            "#1A2B3C4",
        ] {
            assert!(hex(bad).is_err(), "{bad}");
        }
    }
}
