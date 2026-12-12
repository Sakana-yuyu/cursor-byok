//go:build windows && (amd64 || arm64)

package grokpicker

import (
	"github.com/wailsapp/wails/v3/pkg/w32"
	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/registry"
)

func darkTheme() bool {
	k, err := registry.OpenKey(registry.CURRENT_USER, `Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`, registry.QUERY_VALUE)
	if err != nil {
		return false
	}
	defer k.Close()
	v, _, err := k.GetIntegerValue("AppsUseLightTheme")
	return err == nil && v == 0
}

type palette struct{ surface, hover, text, arrow uint32 }

var light = palette{w32.RGB(255, 255, 255), w32.RGB(242, 242, 242), w32.RGB(72, 72, 72), w32.RGB(110, 110, 110)}
var dark = palette{w32.RGB(34, 34, 34), w32.RGB(50, 50, 50), w32.RGB(228, 228, 228), w32.RGB(174, 174, 174)}

func drawButton(dc w32.HDC, bounds w32.RECT, model string, night, hover bool) {
	h := bounds.Bottom - bounds.Top
	if h < 10 || bounds.Right-bounds.Left < 2*h {
		return
	}
	colors := light
	if night {
		colors = dark
	}
	brush := w32.CreateSolidBrush(colors.surface)
	if brush == 0 {
		return
	}
	w32.FillRect(dc, &bounds, brush)
	w32.DeleteObject(brush)
	old := w32.SetBkMode(dc, w32.TRANSPARENT)
	defer w32.SetBkMode(dc, old)
	size := max(12, h*13/24)
	arrow := bounds
	arrow.Right -= h / 5
	arrow.Left = arrow.Right - h*3/5
	label := bounds
	label.Left += h / 3
	label.Right = arrow.Left - h/10
	if hover {
		width := drawLabel(dc, label, model, "Segoe UI", size, colors.surface, w32.DT_RIGHT)
		x := max(bounds.Left, label.Right-width-h/3)
		rgn, _, _ := roundedRegion.Call(uintptr(x), 0, uintptr(bounds.Right+1), uintptr(h+1), uintptr(h), uintptr(h))
		if rgn != 0 {
			bg := w32.CreateSolidBrush(colors.hover)
			if bg != 0 {
				fillRegion.Call(uintptr(dc), rgn, uintptr(bg))
				w32.DeleteObject(bg)
			}
			w32.DeleteObject(w32.HRGN(rgn))
		}
	}
	drawLabel(dc, label, model, "Segoe UI", size, colors.text, w32.DT_RIGHT)
	drawLabel(dc, arrow, "\uE70D", "Segoe MDL2 Assets", max(8, h/3), colors.arrow, w32.DT_CENTER)
}

func drawLabel(dc w32.HDC, bounds w32.RECT, text, face string, size int32, color, align uint32) int32 {
	if text == "" || bounds.Right <= bounds.Left {
		return 0
	}
	chars := windows.StringToUTF16(text)
	desc := w32.LOGFONT{Height: -size, Weight: w32.FW_NORMAL, Quality: 5}
	copy(desc.FaceName[:], windows.StringToUTF16(face))
	font := w32.CreateFontIndirect(&desc)
	if font == 0 {
		return 0
	}
	defer w32.DeleteObject(font)
	old := w32.SelectObject(dc, font)
	defer w32.SelectObject(dc, old)
	var measure w32.SIZE
	w32.GetTextExtentPoint32(dc, &chars[0], len(chars)-1, &measure)
	if face == "Segoe UI" && measure.CX > bounds.Right-bounds.Left && size > max(11, (bounds.Bottom-bounds.Top)*11/28) {
		return drawLabel(dc, bounds, text, face, size-1, color, align)
	}
	prev := w32.SetTextColor(dc, color)
	defer w32.SetTextColor(dc, prev)
	w32.DrawText(dc, chars, len(chars)-1, &bounds, align|w32.DT_SINGLELINE|w32.DT_VCENTER|w32.DT_NOPREFIX|w32.DT_END_ELLIPSIS)
	return measure.CX
}
