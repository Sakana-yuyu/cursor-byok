package grokpicker

import (
	"image"
	"strings"

	local "cursor/internal/runtime"
)

// WebView 只接收本次菜单的序号和显示文字。渠道 ID、会话 ID 和供应商配置留在 Go 端。
type panelModel struct {
	Name   string   `json:"name"`
	Detail string   `json:"detail"`
	Effort string   `json:"effort"`
	Levels []string `json:"levels"`
}
type panelData struct {
	Token       string       `json:"token"`
	Chat        bool         `json:"chat"`
	Above       bool         `json:"above"`
	Left        bool         `json:"left"`
	Dark        bool         `json:"dark"`
	Current     int          `json:"current"`
	DefaultName string       `json:"defaultName,omitempty"`
	Models      []panelModel `json:"models"`
}
type panelAction struct {
	Token string `json:"token"`
	Kind  string `json:"kind"`
	Index int    `json:"index"`
	Level int    `json:"level"`
}

func panelSnapshot(menu local.GrokBuildMenu, chat bool) panelData {
	data := panelData{Chat: chat, Current: -2, Models: make([]panelModel, 0, len(menu.Models))}
	choice := menu.CurrentChoice()
	auto := automatic(menu, chat)
	if model, ok := menu.Find(choice.ID); auto && ok {
		data.Current = -1
		data.DefaultName = modelLabel(model)
	}
	counts := make(map[string]int)
	for _, m := range menu.Models {
		counts[modelLabel(m)]++
	}
	for i, m := range menu.Models {
		name := modelLabel(m)
		detail := singleLine(m.GroupName, 48)
		if counts[name] > 1 {
			if detail != "" {
				name += " · " + detail
			} else {
				name += " · " + singleLine(m.Model, 48)
			}
		}
		if id := singleLine(m.Model, 96); id != "" && id != name {
			detail = strings.Trim(strings.Join([]string{detail, id}, " · "), " ·")
		}
		level := m.Effort
		if m.ID == choice.ID && !auto {
			data.Current = i
			if choice.Effort != "" {
				level = choice.Effort
			}
		}
		levels := make([]string, len(m.Efforts))
		for j, key := range m.Efforts {
			levels[j] = singleLine(local.ThinkingEffortDisplayName(key), 32)
		}
		data.Models = append(data.Models, panelModel{Name: name, Detail: detail, Effort: singleLine(local.ThinkingEffortDisplayName(level), 32), Levels: levels})
	}
	return data
}

func (a panelAction) selection(m local.GrokBuildMenu) (local.GrokBuildChoice, bool) {
	if a.Kind == "auto" {
		return local.GrokBuildChoice{}, true
	}
	if a.Index < 0 || a.Index >= len(m.Models) {
		return local.GrokBuildChoice{}, false
	}
	model := m.Models[a.Index]
	target := local.GrokBuildChoice{ID: model.ID}
	switch a.Kind {
	case "level":
		if a.Level < 0 || a.Level >= len(model.Efforts) {
			return local.GrokBuildChoice{}, false
		}
		target.Effort = model.Efforts[a.Level]
	case "model":
		if current := m.CurrentChoice(); current.ID == model.ID {
			target.Effort = current.Effort
		}
	default:
		return local.GrokBuildChoice{}, false
	}
	return target, m.Accepts(target)
}

// 以输入框为锚点。下方空间不足时上翻，右边不足时向左展开。坐标允许负值副屏。
func panelBounds(work, button image.Rectangle, dpi, count int) (image.Rectangle, bool, bool) {
	if dpi <= 0 {
		dpi = 96
	}
	px := func(n int) int { return (n*dpi + 48) / 96 }
	pad := px(12)
	width := min(work.Dx(), px(493))
	// 双层布局在模型行之外需要 187 像素，另留 7 像素给缩放取整。
	fixedHeight := 194
	if width < px(488) {
		fixedHeight += 17 // 单列用 32 像素返回键替代 15 像素侧栏偏移。
	}
	content := max(264, fixedHeight+32*min(7, count))
	height := min(px(content), max(button.Min.Y-work.Min.Y, work.Max.Y-button.Max.Y)-px(3))
	if width < px(225) || height < px(174) {
		return image.Rectangle{}, false, false
	}
	above := work.Max.Y-button.Max.Y < height+px(3) && button.Min.Y-work.Min.Y >= height
	left := work.Max.X-button.Max.X < px(254) && button.Max.X-work.Min.X > work.Max.X-button.Min.X
	x := button.Max.X - px(228) - pad
	if left {
		x = button.Max.X + pad - width
	}
	x = max(work.Min.X, min(x, work.Max.X-width))
	y := button.Max.Y + px(4) - pad
	if above {
		y = button.Min.Y - px(4) + pad - height
	}
	y = max(work.Min.Y, min(y, work.Max.Y-height))
	return image.Rect(x, y, x+width, y+height), above, left
}
