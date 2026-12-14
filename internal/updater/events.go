package updater

const (
	EventState    = "update:state"
	EventProgress = "update:progress"
	EventReady    = "update:ready"
	EventError    = "update:error"
)

type StatePayload struct {
	State        string  `json:"state"`
	Version      string  `json:"version,omitempty"`
	ReleaseDate  string  `json:"releaseDate,omitempty"`
	ReleaseNotes string  `json:"releaseNotes,omitempty"`
	Downloaded   int64   `json:"downloaded,omitempty"`
	Total        int64   `json:"total,omitempty"`
	Percentage   float64 `json:"percentage,omitempty"`
	Error        string  `json:"error,omitempty"`
	Message      string  `json:"message,omitempty"`
	Prompt       bool    `json:"prompt,omitempty"`
	PromptKind   string  `json:"promptKind,omitempty"`
}

type ProgressPayload struct {
	State      string  `json:"state"`
	Version    string  `json:"version,omitempty"`
	Downloaded int64   `json:"downloaded"`
	Total      int64   `json:"total"`
	Percentage float64 `json:"percentage"`
}

type ReadyPayload struct {
	State        string `json:"state"`
	Version      string `json:"version,omitempty"`
	ReleaseDate  string `json:"releaseDate,omitempty"`
	ReleaseNotes string `json:"releaseNotes,omitempty"`
	Prompt       bool   `json:"prompt,omitempty"`
	PromptKind   string `json:"promptKind,omitempty"`
	// Manual 标记本次提示由用户主动「检查更新」触发：自动触发的提示可被
	// 前端的「跳过此版本」记忆抑制，手动检查永远展示（上游 issue #119）。
	Manual bool `json:"manual,omitempty"`
}

type ErrorPayload struct {
	State      string `json:"state"`
	Version    string `json:"version,omitempty"`
	Error      string `json:"error,omitempty"`
	Prompt     bool   `json:"prompt,omitempty"`
	PromptKind string `json:"promptKind,omitempty"`
}
