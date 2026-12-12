package runtime

import "slices"

type GrokBuildChoice struct {
	ID     string
	Effort string
}

// GrokBuildModel 仅描述本地选项，禁止将供应商地址、请求头、密钥传给菜单。
type GrokBuildModel struct {
	ID, Name, Model, GroupName string
	Effort                     string
	Efforts                    []string
}

type GrokBuildMenu struct {
	Enabled        bool
	Profile        string
	Models         []GrokBuildModel
	DefaultID      string
	OverrideID     string
	DefaultEffort  string
	OverrideEffort string
}

// 同一聊天可以在两份资料中各选一次模型。资料只表示选择范围，不包含账号信息。
type GrokBuildScope struct {
	Profile string
	Chat    string
}

func (m GrokBuildMenu) Scope(chat string) GrokBuildScope {
	return GrokBuildScope{Profile: m.Profile, Chat: chat}
}

// 已选渠道被停用时保留原 ID，由调用处提示重新选择，避免把对话发给另一个供应商。
func (m GrokBuildMenu) CurrentID() string {
	if m.OverrideID != "" {
		return m.OverrideID
	}
	if m.DefaultID != "" {
		return m.DefaultID
	}
	if len(m.Models) > 0 {
		return m.Models[0].ID
	}
	return ""
}

// 空 ID 表示 Auto。原生请求另带参数时，路由层优先采用原生选择。
func (m GrokBuildMenu) Accepts(c GrokBuildChoice) bool {
	if !m.Enabled || len(m.Models) == 0 {
		return false
	}
	if c.ID == "" {
		return c.Effort == ""
	}
	model, ok := m.Find(c.ID)
	return ok && (c.Effort == "" || slices.Contains(model.Efforts, c.Effort))
}

func (m GrokBuildMenu) CurrentChoice() GrokBuildChoice {
	choice := GrokBuildChoice{ID: m.CurrentID(), Effort: m.DefaultEffort}
	if m.OverrideID != "" {
		choice.Effort = m.OverrideEffort
	}
	if !m.Accepts(choice) {
		choice.Effort = ""
	}
	return choice
}

func (m GrokBuildMenu) Find(id string) (GrokBuildModel, bool) {
	for _, option := range m.Models {
		if option.ID == id {
			return option, true
		}
	}
	return GrokBuildModel{}, false
}
