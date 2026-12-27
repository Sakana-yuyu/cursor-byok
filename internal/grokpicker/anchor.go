package grokpicker

import (
	"image"
	"strings"

	"github.com/google/uuid"
)

const (
	lockedClass = "ui-model-picker__trigger--locked"
	panePrefix  = "tabpanel-chat-title-"
	tabPrefix   = "tab-chat-title-"
)

// 窗口辅助功能树只查询模型、运行环境和会话面板，不请求编辑框或聊天正文。
type control struct {
	id, class, name string
	box             image.Rectangle
}

type anchor struct {
	box  image.Rectangle
	chat string
}

var fixedLabels = []string{"Grok 4.7", "Cursor Grok 4.6 Medium", "Composer 2.5 Fast", "Composer 2.5"}
var localNames = []string{
	"这台电脑 环境", "这台电脑，选择环境", "This PC environment", "This PC, select environment",
	"This Computer environment", "This Computer, select environment", "環境：このPC", "このPC、環境を選択",
	"Umgebung Dieser PC", "Dieser PC, Umgebung auswählen", "Entorno: Este PC", "Este PC, seleccionar entorno",
	"Environnement Ce PC", "Ce PC, sélectionner un environnement", "이 PC 환경", "이 PC, 환경 선택",
	"Ambiente Este PC", "Este PC, selecionar ambiente", "Miljön Den här datorn", "Den här datorn, välj miljö",
}

func (c control) isModel() bool {
	if strings.Contains(c.class, "ui-model-picker__trigger") {
		return strings.Contains(" "+c.class+" ", " "+lockedClass+" ")
	}
	// 部分 Chromium 版本未公开 CSS 类。限制在新版按钮 ID 和已知固定名称。
	return strings.HasPrefix(c.id, "base-ui-") && contains(fixedLabels, c.name)
}

func contains(names []string, name string) bool {
	for _, item := range names {
		if strings.EqualFold(item, name) {
			return true
		}
	}
	return false
}

func locate(window image.Rectangle, elements []control) (anchor, bool) {
	var result anchor
	var env image.Rectangle
	var panel, tab *control
	var tabs int
	for i := range elements {
		c := &elements[i]
		if c.box.Empty() || !c.box.Overlaps(window) {
			continue
		}
		switch {
		case strings.HasPrefix(c.id, panePrefix):
			if panel != nil {
				return anchor{}, false
			}
			panel = c
		case strings.HasPrefix(c.id, tabPrefix):
			tab = c
			tabs++
		case c.isModel():
			if !result.box.Empty() || !c.box.In(window) {
				return anchor{}, false
			}
			result.box = c.box
		case contains(localNames, c.name):
			if !env.Empty() {
				return anchor{}, false
			}
			env = c.box
		}
	}
	b := result.box
	h := b.Dy()
	if h < 16 || h > 115 || b.Dx() < h*2 || b.Dx() > h*16 || env.Empty() || env.Min.X >= b.Max.X {
		return anchor{}, false
	}
	if panel == nil {
		if tabs > 1 {
			return anchor{}, false
		}
		panel = tab
	} else if tabs > 0 {
		active := tabPrefix + strings.TrimPrefix(panel.id, panePrefix)
		found := false
		for _, c := range elements {
			if c.id == active && c.box.Overlaps(window) {
				found = true
				break
			}
		}
		if !found {
			return anchor{}, false
		}
	}
	draft := panel == nil || strings.HasSuffix(panel.id, "-new-agent")
	below := env.Min.Y >= b.Max.Y-h/3 && env.Min.Y <= b.Max.Y+2*h
	// 新建聊天页的仓库、分支和本机环境在同一行，位于输入框上方。
	gap := b.Min.Y - env.Max.Y
	above := draft && gap >= h && gap <= 6*h && env.Max.X >= b.Min.X-18*h
	if !below && !above {
		return anchor{}, false
	}
	if !draft {
		if len(panel.id) < len(tabPrefix)+37 {
			return anchor{}, false
		}
		id := panel.id[len(panel.id)-36:]
		if _, err := uuid.Parse(id); err != nil || panel.id[len(panel.id)-37] != '-' {
			return anchor{}, false
		}
		result.chat = id
	}
	return result, true
}
