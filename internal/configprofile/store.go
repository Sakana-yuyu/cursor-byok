package configprofile

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"sort"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	serverconfig "cursor/internal/backend/server/config"
	"cursor/internal/controlcenter"

	"github.com/google/uuid"
)

const (
	schemaVersion = 1
	maxJSONBytes  = 1 << 20
)

var allowedDomains = map[string]struct{}{
	"models": {}, "model_groups": {}, "routing": {}, "delegation": {},
	"skills_mcp": {}, "computer_use": {}, "appearance": {},
}

type Summary struct {
	ID              string   `json:"id"`
	Name            string   `json:"name"`
	Description     string   `json:"description,omitempty"`
	Domains         []string `json:"domains"`
	CreatedAtUnixMS int64    `json:"createdAtUnixMs"`
	UpdatedAtUnixMS int64    `json:"updatedAtUnixMs"`
}

type SaveRequest struct {
	Name        string   `json:"name"`
	Description string   `json:"description,omitempty"`
	Domains     []string `json:"domains"`
}

type Change struct {
	Path       string `json:"path"`
	ChangeKind string `json:"changeKind"`
	Sensitive  bool   `json:"sensitive"`
}

type CredentialBinding struct {
	AdapterID string `json:"adapterId"`
	State     string `json:"state"`
}

type Preview struct {
	Profile  Summary             `json:"profile"`
	Changes  []Change            `json:"changes"`
	Bindings []CredentialBinding `json:"bindings"`
	CanApply bool                `json:"canApply"`
}

type ApplyPreparation struct {
	controlcenter.PreparedOperation
	Preview Preview `json:"preview"`
}

type storedProfile struct {
	SchemaVersion int             `json:"schemaVersion"`
	Summary       Summary         `json:"summary"`
	Payload       json.RawMessage `json:"payload"`
}

type Store struct {
	root string
	mu   sync.Mutex
	ops  map[string]pendingApply
}

type pendingApply struct {
	token     string
	expiresAt time.Time
	used      bool
	profileID string
}

func New(root string) *Store {
	return &Store{root: root, ops: map[string]pendingApply{}}
}

func (store *Store) List() ([]Summary, error) {
	profiles, err := store.loadAll()
	if err != nil {
		return nil, err
	}
	items := make([]Summary, 0, len(profiles))
	for _, profile := range profiles {
		items = append(items, profile.Summary)
	}
	sort.SliceStable(items, func(i, j int) bool { return items[i].UpdatedAtUnixMS > items[j].UpdatedAtUnixMS })
	if items == nil {
		items = []Summary{}
	}
	return items, nil
}

func (store *Store) SaveCurrent(name, description string, domains []string, cfg serverconfig.Config) (Summary, error) {
	summary, err := validateMeta(name, description, domains)
	if err != nil {
		return Summary{}, err
	}
	now := time.Now().UnixMilli()
	summary.ID = uuid.NewString()
	summary.CreatedAtUnixMS = now
	summary.UpdatedAtUnixMS = now
	payload, err := extractPayload(cfg, summary.Domains)
	if err != nil {
		return Summary{}, err
	}
	if err := store.write(storedProfile{SchemaVersion: schemaVersion, Summary: summary, Payload: payload}); err != nil {
		return Summary{}, controlcenter.WrapError("profile_save_failed", "save profile failed", err)
	}
	return summary, nil
}

func (store *Store) Delete(profileID string) (controlcenter.OperationResult, error) {
	profile, err := store.load(profileID)
	if err != nil {
		return controlcenter.OperationResult{}, err
	}
	path := store.profilePath(profile.Summary.ID)
	if err := os.Remove(path); err != nil && !os.IsNotExist(err) {
		return controlcenter.OperationResult{}, err
	}
	return controlcenter.OperationResult{OperationID: profile.Summary.ID, State: "succeeded", FinishedAtUnixMS: time.Now().UnixMilli()}, nil
}

func (store *Store) Preview(profileID string, current serverconfig.Config) (Preview, error) {
	profile, err := store.load(profileID)
	if err != nil {
		return Preview{}, err
	}
	if profile.SchemaVersion != schemaVersion {
		return Preview{Profile: profile.Summary, CanApply: false}, controlcenter.NewError("profile_schema_unsupported", "profile schema is unsupported")
	}
	incoming, err := decodePayload(profile.Payload)
	if err != nil {
		return Preview{}, err
	}
	preview := Preview{
		Profile:  profile.Summary,
		Changes:  diffPayload(current, incoming, profile.Summary.Domains),
		Bindings: resolveBindings(current, incoming),
		CanApply: true,
	}
	for _, binding := range preview.Bindings {
		if binding.State != "resolved" {
			preview.CanApply = false
		}
	}
	return preview, nil
}

func (store *Store) PrepareApply(profileID string, current serverconfig.Config) (ApplyPreparation, error) {
	preview, err := store.Preview(profileID, current)
	if err != nil {
		return ApplyPreparation{}, err
	}
	if !preview.CanApply {
		return ApplyPreparation{}, controlcenter.NewError("profile_binding_missing", "credential binding is missing or ambiguous")
	}
	token := uuid.NewString()
	store.mu.Lock()
	// 顺手清理已过期的待确认操作：ops 只增不删会让长驻桌面进程缓慢累积。
	now := time.Now()
	for key, op := range store.ops {
		if now.After(op.expiresAt) {
			delete(store.ops, key)
		}
	}
	store.ops[token] = pendingApply{token: token, expiresAt: now.Add(60 * time.Second), profileID: profileID}
	store.mu.Unlock()
	return ApplyPreparation{
		PreparedOperation: controlcenter.PreparedOperation{
			OperationID:       "apply-" + profileID,
			ConfirmationToken: token,
			ExpiresAtUnixMS:   time.Now().Add(60 * time.Second).UnixMilli(),
			ImpactCodes:       []string{"config_rewrite"},
			RollbackAvailable: true,
		},
		Preview: preview,
	}, nil
}

func (store *Store) ExecuteApply(confirmationToken string, current serverconfig.Config, persist func(serverconfig.Config) (serverconfig.Config, error)) (controlcenter.OperationResult, error) {
	store.mu.Lock()
	pending, ok := store.ops[strings.TrimSpace(confirmationToken)]
	if !ok || time.Now().After(pending.expiresAt) {
		store.mu.Unlock()
		return controlcenter.OperationResult{}, controlcenter.NewError("confirmation_expired", "confirmation expired")
	}
	if pending.used {
		store.mu.Unlock()
		return controlcenter.OperationResult{}, controlcenter.NewError("confirmation_already_used", "confirmation already used")
	}
	pending.used = true
	store.ops[pending.token] = pending
	store.mu.Unlock()
	// 本次 token 已消费：无论后续成功还是失败都不再可用，执行结束即删除，
	// 避免 ops map 随每次预览/应用无限增长。
	defer func() {
		store.mu.Lock()
		delete(store.ops, pending.token)
		store.mu.Unlock()
	}()
	profile, err := store.load(pending.profileID)
	if err != nil {
		return controlcenter.OperationResult{}, err
	}
	incoming, err := decodePayload(profile.Payload)
	if err != nil {
		return controlcenter.OperationResult{}, err
	}
	backupDir := filepath.Join(store.root, "backups", pending.token)
	if err := os.MkdirAll(backupDir, 0o700); err != nil {
		return controlcenter.OperationResult{}, controlcenter.NewError("profile_backup_failed", "create backup failed")
	}
	raw, err := json.Marshal(current)
	if err != nil {
		return controlcenter.OperationResult{}, controlcenter.NewError("profile_backup_failed", "marshal backup failed")
	}
	if err := os.WriteFile(filepath.Join(backupDir, "config.snapshot"), raw, 0o600); err != nil {
		return controlcenter.OperationResult{}, controlcenter.NewError("profile_backup_failed", "write backup failed")
	}
	merged := mergeConfig(current, incoming, profile.Summary.Domains)
	normalized, err := persist(merged)
	if err != nil {
		rollbackState := "failed"
		if _, rollbackErr := persist(current); rollbackErr == nil {
			rollbackState = "succeeded"
		}
		return controlcenter.OperationResult{OperationID: pending.token, State: "rolled_back", ErrorCode: "profile_apply_failed", RollbackState: rollbackState, FinishedAtUnixMS: time.Now().UnixMilli()}, controlcenter.NewError("profile_apply_failed", "apply failed")
	}
	// 保存后重新读取的归一化校验：persist 回调本身是 Save(归一化)+Load(重读)。
	// 这里做防退化兜底——models 域不在本次应用范围时适配器列表必须原样保留，
	// 在范围内时也不允许被清空；否则视为应用失败并自动恢复快照。
	modelsRequested := false
	for _, domain := range profile.Summary.Domains {
		if domain == "models" {
			modelsRequested = true
			break
		}
	}
	dropped := false
	if !modelsRequested && len(normalized.ModelAdapters) < len(current.ModelAdapters) {
		dropped = true
	}
	if modelsRequested && len(merged.ModelAdapters) > 0 && len(normalized.ModelAdapters) == 0 {
		dropped = true
	}
	if dropped {
		rollbackState := "failed"
		if _, rollbackErr := persist(current); rollbackErr == nil {
			rollbackState = "succeeded"
		}
		return controlcenter.OperationResult{OperationID: pending.token, State: "rolled_back", ErrorCode: "profile_apply_verification_failed", RollbackState: rollbackState, FinishedAtUnixMS: time.Now().UnixMilli()}, controlcenter.NewError("profile_apply_verification_failed", "re-read config lost model adapters")
	}
	store.cleanupBackups()
	return controlcenter.OperationResult{OperationID: pending.token, State: "succeeded", RollbackState: "available", FinishedAtUnixMS: time.Now().UnixMilli()}, nil
}

func (store *Store) Export(profileID string) (controlcenter.SanitizedExport, error) {
	profile, err := store.load(profileID)
	if err != nil {
		return controlcenter.SanitizedExport{}, err
	}
	payload, err := json.MarshalIndent(profile, "", "  ")
	if err != nil {
		return controlcenter.SanitizedExport{}, err
	}
	if containsSecret(payload) {
		return controlcenter.SanitizedExport{}, controlcenter.NewError("profile_export_failed", "profile contains secrets")
	}
	dir := filepath.Join(store.root, "exports")
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return controlcenter.SanitizedExport{}, err
	}
	name := "profile-" + profile.Summary.ID + ".json"
	path := filepath.Join(dir, name)
	if err := os.WriteFile(path, payload, 0o600); err != nil {
		return controlcenter.SanitizedExport{}, err
	}
	sum := sha256.Sum256(payload)
	return controlcenter.SanitizedExport{Path: name, SHA256: hex.EncodeToString(sum[:])}, nil
}

func (store *Store) Import(content string) (Preview, error) {
	if len(content) > maxJSONBytes {
		return Preview{}, controlcenter.NewError("profile_import_too_large", "import json exceeds 1 mib")
	}
	var profile storedProfile
	if err := json.Unmarshal([]byte(content), &profile); err != nil {
		return Preview{}, controlcenter.NewError("profile_import_invalid_schema", "import json is invalid")
	}
	if profile.SchemaVersion != schemaVersion {
		return Preview{Profile: profile.Summary, CanApply: false}, controlcenter.NewError("profile_schema_unsupported", "profile schema is unsupported")
	}
	if containsSecret([]byte(content)) {
		return Preview{}, controlcenter.NewError("profile_import_invalid_schema", "import contains secrets")
	}
	if profile.Summary.ID == "" || !validProfileID(profile.Summary.ID) {
		// 导入文件的 ID 不可信（可能是恶意构造的路径遍历载荷）：
		// 非法/缺失 ID 一律重新生成，既中和攻击面又不阻断正常导入。
		profile.Summary.ID = uuid.NewString()
	}
	now := time.Now().UnixMilli()
	profile.Summary.CreatedAtUnixMS = now
	profile.Summary.UpdatedAtUnixMS = now
	if err := store.write(profile); err != nil {
		return Preview{}, err
	}
	return Preview{Profile: profile.Summary, CanApply: false}, nil
}

func (store *Store) Count() int {
	items, _ := store.List()
	return len(items)
}

func (store *Store) write(profile storedProfile) error {
	if !validProfileID(profile.Summary.ID) {
		// ID 来自导入文件内容或存储摘要，均不可信；非法 ID 直接拒绝，
		// 防止路径遍历把 profile 写到 profiles 目录之外。
		return controlcenter.NewError("profile_id_invalid", "profile id is invalid")
	}
	if err := os.MkdirAll(filepath.Join(store.root, "profiles"), 0o700); err != nil {
		return err
	}
	payload, err := json.MarshalIndent(profile, "", "  ")
	if err != nil {
		return err
	}
	path := store.profilePath(profile.Summary.ID)
	// 唯一临时文件名：并发导入同一 ID 时不再共用 .tmp 导致 Rename 失败或内容交错；
	// Sync 后再 Rename，避免断电留下空文件。
	tmpFile, err := os.CreateTemp(filepath.Dir(path), filepath.Base(path)+".*.tmp")
	if err != nil {
		return err
	}
	tmp := tmpFile.Name()
	if _, err := tmpFile.Write(payload); err != nil {
		_ = tmpFile.Close()
		_ = os.Remove(tmp)
		return err
	}
	if err := tmpFile.Sync(); err != nil {
		_ = tmpFile.Close()
		_ = os.Remove(tmp)
		return err
	}
	if err := tmpFile.Close(); err != nil {
		_ = os.Remove(tmp)
		return err
	}
	if err := os.Rename(tmp, path); err != nil {
		_ = os.Remove(tmp)
		return err
	}
	return nil
}

// validProfileID reports whether an ID is safe to use as a file name inside
// the profiles directory. Profile IDs reach profilePath from three sources:
// frontend requests, imported file content, and stored summaries — all of them
// untrusted for path construction, so IDs containing traversal sequences or
// path separators are rejected outright.
func validProfileID(id string) bool {
	id = strings.TrimSpace(id)
	if id == "" || len(id) > 128 || strings.Contains(id, "..") || strings.ContainsAny(id, `/\`) {
		return false
	}
	for _, r := range id {
		switch {
		case r >= 'A' && r <= 'Z', r >= 'a' && r <= 'z', r >= '0' && r <= '9', r == '.', r == '_', r == '-':
		default:
			return false
		}
	}
	return true
}

func (store *Store) load(id string) (storedProfile, error) {
	id = strings.TrimSpace(id)
	if !validProfileID(id) {
		return storedProfile{}, controlcenter.NewError("profile_not_found", "profile not found")
	}
	raw, err := os.ReadFile(store.profilePath(id))
	if err != nil {
		return storedProfile{}, controlcenter.NewError("profile_not_found", "profile not found")
	}
	var profile storedProfile
	if err := json.Unmarshal(raw, &profile); err != nil {
		return storedProfile{}, controlcenter.NewError("profile_store_unreadable", "profile is unreadable")
	}
	return profile, nil
}

func (store *Store) loadAll() ([]storedProfile, error) {
	dir := filepath.Join(store.root, "profiles")
	entries, err := os.ReadDir(dir)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, controlcenter.NewError("profile_store_unreadable", "profile store is unreadable")
	}
	items := make([]storedProfile, 0, len(entries))
	for _, entry := range entries {
		if entry.IsDir() || !strings.HasSuffix(entry.Name(), ".json") {
			continue
		}
		raw, err := os.ReadFile(filepath.Join(dir, entry.Name()))
		if err != nil {
			continue
		}
		var profile storedProfile
		if json.Unmarshal(raw, &profile) == nil {
			items = append(items, profile)
		}
	}
	return items, nil
}

func (store *Store) profilePath(id string) string {
	return filepath.Join(store.root, "profiles", id+".json")
}

func (store *Store) cleanupBackups() {
	dir := filepath.Join(store.root, "backups")
	entries, err := os.ReadDir(dir)
	if err != nil || len(entries) <= 10 {
		return
	}
	sort.Slice(entries, func(i, j int) bool { return entries[i].Name() > entries[j].Name() })
	for _, entry := range entries[10:] {
		_ = os.RemoveAll(filepath.Join(dir, entry.Name()))
	}
}

func validateMeta(name, description string, domains []string) (Summary, error) {
	name = strings.TrimSpace(name)
	description = strings.TrimSpace(description)
	if utf8.RuneCountInString(name) < 1 || utf8.RuneCountInString(name) > 80 {
		return Summary{}, controlcenter.NewError("profile_name_invalid", "profile name is invalid")
	}
	if utf8.RuneCountInString(description) > 500 {
		return Summary{}, controlcenter.NewError("profile_name_invalid", "profile description is too long")
	}
	seen := map[string]struct{}{}
	clean := make([]string, 0, len(domains))
	for _, domain := range domains {
		domain = strings.TrimSpace(domain)
		if _, ok := allowedDomains[domain]; !ok {
			continue
		}
		if _, ok := seen[domain]; ok {
			continue
		}
		seen[domain] = struct{}{}
		clean = append(clean, domain)
	}
	if len(clean) == 0 {
		return Summary{}, controlcenter.NewError("profile_name_invalid", "domains are invalid")
	}
	sort.Strings(clean)
	return Summary{Name: name, Description: description, Domains: clean}, nil
}

type profilePayload struct {
	Adapters    []map[string]any                 `json:"adapters,omitempty"`
	Routing     *serverconfig.RoutingConfig      `json:"routing,omitempty"`
	Delegation  *serverconfig.DelegationConfig   `json:"delegation,omitempty"`
	SkillMCP    *serverconfig.SkillMCPScanConfig `json:"skillMcpScan,omitempty"`
	ComputerUse *serverconfig.ComputerUseConfig  `json:"computerUse,omitempty"`
	HomeMetrics *serverconfig.HomeMetricsConfig  `json:"homeMetrics,omitempty"`
}

func extractPayload(cfg serverconfig.Config, domains []string) (json.RawMessage, error) {
	payload := profilePayload{}
	wanted := map[string]struct{}{}
	for _, domain := range domains {
		wanted[domain] = struct{}{}
	}
	if _, ok := wanted["models"]; ok {
		payload.Adapters = sanitizeAdapters(cfg.ModelAdapters)
	}
	if _, ok := wanted["model_groups"]; ok && payload.Adapters == nil {
		payload.Adapters = sanitizeAdapters(cfg.ModelAdapters)
	}
	if _, ok := wanted["routing"]; ok {
		routing := cfg.Routing
		payload.Routing = &routing
	}
	if _, ok := wanted["delegation"]; ok {
		delegation := cfg.Delegation
		payload.Delegation = &delegation
	}
	if _, ok := wanted["skills_mcp"]; ok {
		scan := cfg.SkillMCPScan
		payload.SkillMCP = &scan
	}
	if _, ok := wanted["computer_use"]; ok {
		use := cfg.ComputerUse
		payload.ComputerUse = &use
	}
	if _, ok := wanted["appearance"]; ok {
		metrics := cfg.HomeMetrics
		payload.HomeMetrics = &metrics
	}
	raw, err := json.Marshal(payload)
	if err != nil {
		return nil, err
	}
	if containsSecret(raw) {
		return nil, controlcenter.NewError("profile_save_failed", "extracted profile contains secrets")
	}
	return raw, nil
}

func sanitizeAdapters(adapters []serverconfig.ModelAdapterConfig) []map[string]any {
	items := make([]map[string]any, 0, len(adapters))
	for _, adapter := range adapters {
		items = append(items, map[string]any{
			"id":                      adapter.ID,
			"displayName":             adapter.DisplayName,
			"groupName":               adapter.GroupName,
			"type":                    adapter.Type,
			"supplierID":              adapter.SupplierID,
			"protocolMode":            adapter.ProtocolMode,
			"baseURL":                 adapter.BaseURL,
			"modelID":                 adapter.ModelID,
			"reasoningEffort":         adapter.ReasoningEffort,
			"openAIEndpoint":          adapter.OpenAIEndpoint,
			"contextWindowTokens":     adapter.ContextWindowTokens,
			"maxCompletionTokens":     adapter.MaxCompletionTokens,
			"anthropicMaxTokens":      adapter.AnthropicMaxTokens,
			"anthropicThinkingEffort": adapter.AnthropicThinkingEffort,
			"thinkingBudgetTokens":    adapter.ThinkingBudgetTokens,
			"fastMode":                adapter.FastMode,
			"openAIServiceTier":       adapter.OpenAIServiceTier,
			"customHeadersEnabled":    adapter.CustomHeadersEnabled,
			"pricing":                 adapter.Pricing,
		})
	}
	return items
}

func decodePayload(raw json.RawMessage) (profilePayload, error) {
	var payload profilePayload
	if err := json.Unmarshal(raw, &payload); err != nil {
		return profilePayload{}, err
	}
	return payload, nil
}

func resolveBindings(current serverconfig.Config, incoming profilePayload) []CredentialBinding {
	if len(incoming.Adapters) == 0 {
		return nil
	}
	counts := map[string]int{}
	keys := map[string]bool{}
	for _, adapter := range current.ModelAdapters {
		id := strings.TrimSpace(adapter.ID)
		if id == "" {
			continue
		}
		counts[id]++
		keys[id] = strings.TrimSpace(adapter.APIKey) != ""
	}
	bindings := make([]CredentialBinding, 0, len(incoming.Adapters))
	for _, adapter := range incoming.Adapters {
		id, _ := adapter["id"].(string)
		id = strings.TrimSpace(id)
		if id == "" {
			bindings = append(bindings, CredentialBinding{AdapterID: "unknown", State: "missing"})
			continue
		}
		state := "resolved"
		if counts[id] == 0 || !keys[id] {
			state = "missing"
		} else if counts[id] > 1 {
			state = "ambiguous"
		}
		bindings = append(bindings, CredentialBinding{AdapterID: id, State: state})
	}
	return bindings
}

func diffPayload(current serverconfig.Config, incoming profilePayload, domains []string) []Change {
	wanted := map[string]struct{}{}
	for _, domain := range domains {
		wanted[domain] = struct{}{}
	}
	changes := make([]Change, 0)
	if incoming.Routing != nil {
		if _, ok := wanted["routing"]; ok {
			if incoming.Routing.Mode != current.Routing.Mode {
				changes = append(changes, Change{Path: "/routing/mode", ChangeKind: "update", Sensitive: false})
			}
			if incoming.Routing.GrokBuildMode != "" && incoming.Routing.GrokBuildMode != current.Routing.GrokBuildMode {
				changes = append(changes, Change{Path: "/routing/grokBuildMode", ChangeKind: "update"})
			}
			if incoming.Routing.GrokBuildMode != "" && incoming.Routing.GrokBuildModelID != current.Routing.GrokBuildModelID {
				changes = append(changes, Change{Path: "/routing/grokBuildModelID", ChangeKind: "update"})
			}
			if incoming.Routing.GrokBuildMode != "" && incoming.Routing.GrokBuildEffort != current.Routing.GrokBuildEffort {
				changes = append(changes, Change{Path: "/routing/grokBuildEffort", ChangeKind: "update"})
			}
			if incoming.Routing.GrokBuildMode != "" && incoming.Routing.GrokBuildChatPicker != current.Routing.GrokBuildChatPicker {
				changes = append(changes, Change{Path: "/routing/grokBuildChatPicker", ChangeKind: "update"})
			}
			if incoming.Routing.GrokBuildProfile != "" {
				if incoming.Routing.GrokBuildProfile != current.Routing.GrokBuildProfile {
					changes = append(changes, Change{Path: "/routing/grokBuildProfile", ChangeKind: "update"})
				}
				if incoming.Routing.GrokBuildLocalModelID != current.Routing.GrokBuildLocalModelID {
					changes = append(changes, Change{Path: "/routing/grokBuildLocalModelID", ChangeKind: "update"})
				}
				if incoming.Routing.GrokBuildLocalEffort != current.Routing.GrokBuildLocalEffort {
					changes = append(changes, Change{Path: "/routing/grokBuildLocalEffort", ChangeKind: "update"})
				}
				if incoming.Routing.GrokBuildLocalAuto != current.Routing.GrokBuildLocalAuto {
					changes = append(changes, Change{Path: "/routing/grokBuildLocalAuto", ChangeKind: "update"})
				}
			}
		}
	}
	if incoming.Delegation != nil {
		if _, ok := wanted["delegation"]; ok && !reflect.DeepEqual(*incoming.Delegation, current.Delegation) {
			changes = append(changes, Change{Path: "/delegation", ChangeKind: "update", Sensitive: false})
		}
	}
	if incoming.SkillMCP != nil {
		if _, ok := wanted["skills_mcp"]; ok && !reflect.DeepEqual(*incoming.SkillMCP, current.SkillMCPScan) {
			changes = append(changes, Change{Path: "/skills_mcp", ChangeKind: "update", Sensitive: false})
		}
	}
	if incoming.ComputerUse != nil {
		if _, ok := wanted["computer_use"]; ok && !reflect.DeepEqual(*incoming.ComputerUse, current.ComputerUse) {
			changes = append(changes, Change{Path: "/computer_use", ChangeKind: "update", Sensitive: false})
		}
	}
	if incoming.HomeMetrics != nil {
		if _, ok := wanted["appearance"]; ok && !reflect.DeepEqual(*incoming.HomeMetrics, current.HomeMetrics) {
			changes = append(changes, Change{Path: "/appearance", ChangeKind: "update", Sensitive: false})
		}
	}
	if incoming.Adapters != nil {
		if _, ok := wanted["models"]; ok {
			byID := map[string]map[string]any{}
			for _, adapter := range incoming.Adapters {
				id, _ := adapter["id"].(string)
				byID[strings.TrimSpace(id)] = adapter
			}
			for i := range current.ModelAdapters {
				id := strings.TrimSpace(current.ModelAdapters[i].ID)
				patch, ok := byID[id]
				if !ok {
					continue
				}
				for _, field := range adapterPatchFieldDiffs(&current.ModelAdapters[i], patch) {
					changes = append(changes, Change{Path: "/models/" + id + "/" + field, ChangeKind: "update", Sensitive: false})
				}
			}
		}
	}
	return changes
}

// adapterPatchFieldDiffs 返回会被 applyAdapterPatch 实际改写的字段名，
// 语义与 applyAdapterPatch 一一对应：空字符串不覆盖、凭据字段不参与。
func adapterPatchFieldDiffs(adapter *serverconfig.ModelAdapterConfig, patch map[string]any) []string {
	var fields []string
	stringDiffers := func(key string, current string) bool {
		value, ok := patch[key].(string)
		return ok && value != "" && value != current
	}
	intDiffers := func(key string, current int) bool {
		value, ok := patch[key].(float64)
		return ok && int(value) != current
	}
	boolDiffers := func(key string, current bool) bool {
		value, ok := patch[key].(bool)
		return ok && value != current
	}
	if stringDiffers("displayName", adapter.DisplayName) {
		fields = append(fields, "displayName")
	}
	if value, ok := patch["groupName"].(string); ok && value != adapter.GroupName {
		fields = append(fields, "groupName")
	}
	if stringDiffers("type", adapter.Type) {
		fields = append(fields, "type")
	}
	if value, ok := patch["supplierID"].(string); ok && value != adapter.SupplierID {
		fields = append(fields, "supplierID")
	}
	if stringDiffers("protocolMode", adapter.ProtocolMode) {
		fields = append(fields, "protocolMode")
	}
	if stringDiffers("baseURL", adapter.BaseURL) {
		fields = append(fields, "baseURL")
	}
	if stringDiffers("modelID", adapter.ModelID) {
		fields = append(fields, "modelID")
	}
	if stringDiffers("reasoningEffort", adapter.ReasoningEffort) {
		fields = append(fields, "reasoningEffort")
	}
	if stringDiffers("openAIEndpoint", adapter.OpenAIEndpoint) {
		fields = append(fields, "openAIEndpoint")
	}
	if value, ok := patch["openAIServiceTier"].(string); ok && value != adapter.OpenAIServiceTier {
		fields = append(fields, "openAIServiceTier")
	}
	if stringDiffers("anthropicThinkingEffort", adapter.AnthropicThinkingEffort) {
		fields = append(fields, "anthropicThinkingEffort")
	}
	if intDiffers("contextWindowTokens", adapter.ContextWindowTokens) {
		fields = append(fields, "contextWindowTokens")
	}
	if intDiffers("maxCompletionTokens", adapter.MaxCompletionTokens) {
		fields = append(fields, "maxCompletionTokens")
	}
	if intDiffers("anthropicMaxTokens", adapter.AnthropicMaxTokens) {
		fields = append(fields, "anthropicMaxTokens")
	}
	if intDiffers("thinkingBudgetTokens", adapter.ThinkingBudgetTokens) {
		fields = append(fields, "thinkingBudgetTokens")
	}
	if boolDiffers("fastMode", adapter.FastMode) {
		fields = append(fields, "fastMode")
	}
	if boolDiffers("customHeadersEnabled", adapter.CustomHeadersEnabled) {
		fields = append(fields, "customHeadersEnabled")
	}
	if value, ok := patch["pricing"]; ok {
		incoming, incomingErr := json.Marshal(value)
		current, currentErr := json.Marshal(adapter.Pricing)
		if (incomingErr == nil && currentErr == nil && string(incoming) != string(current)) || (adapter.Pricing == nil) != (value == nil) {
			fields = append(fields, "pricing")
		}
	}
	return fields
}

func mergeConfig(current serverconfig.Config, incoming profilePayload, domains []string) serverconfig.Config {
	wanted := map[string]struct{}{}
	for _, domain := range domains {
		wanted[domain] = struct{}{}
	}
	if incoming.Routing != nil {
		if _, ok := wanted["routing"]; ok {
			current.Routing.Mode = incoming.Routing.Mode
			if incoming.Routing.GrokBuildMode != "" {
				current.Routing.GrokBuildMode = incoming.Routing.GrokBuildMode
				current.Routing.GrokBuildModelID = incoming.Routing.GrokBuildModelID
				current.Routing.GrokBuildEffort = incoming.Routing.GrokBuildEffort
				current.Routing.GrokBuildChatPicker = incoming.Routing.GrokBuildChatPicker
			}
			if incoming.Routing.GrokBuildProfile != "" {
				current.Routing.GrokBuildProfile = incoming.Routing.GrokBuildProfile
				current.Routing.GrokBuildLocalModelID = incoming.Routing.GrokBuildLocalModelID
				current.Routing.GrokBuildLocalEffort = incoming.Routing.GrokBuildLocalEffort
				current.Routing.GrokBuildLocalAuto = incoming.Routing.GrokBuildLocalAuto
			}
			current.Routing.Policy = incoming.Routing.Policy
		}
	}
	if incoming.Delegation != nil {
		if _, ok := wanted["delegation"]; ok {
			current.Delegation = *incoming.Delegation
		}
	}
	if incoming.SkillMCP != nil {
		if _, ok := wanted["skills_mcp"]; ok {
			current.SkillMCPScan = *incoming.SkillMCP
		}
	}
	if incoming.ComputerUse != nil {
		if _, ok := wanted["computer_use"]; ok {
			current.ComputerUse = *incoming.ComputerUse
		}
	}
	if incoming.HomeMetrics != nil {
		if _, ok := wanted["appearance"]; ok {
			current.HomeMetrics = *incoming.HomeMetrics
		}
	}
	if incoming.Adapters != nil {
		if _, ok := wanted["models"]; ok {
			byID := map[string]map[string]any{}
			for _, adapter := range incoming.Adapters {
				id, _ := adapter["id"].(string)
				byID[strings.TrimSpace(id)] = adapter
			}
			for i := range current.ModelAdapters {
				patch, ok := byID[strings.TrimSpace(current.ModelAdapters[i].ID)]
				if !ok {
					continue
				}
				applyAdapterPatch(&current.ModelAdapters[i], patch)
			}
		}
	}
	return current
}

// applyAdapterPatch 把 profile 快照里的非凭据字段回写到现有适配器。
// 凭据（APIKey/请求头 JSON 等）不在快照里，天然保留当前值；字符串字段为空
// 视为快照缺失，不用空值覆盖现状；数值与布尔按快照原样回写（快照来自已
// 归一化配置，零值就是用户配置的真实状态）。
func applyAdapterPatch(adapter *serverconfig.ModelAdapterConfig, patch map[string]any) {
	if value, ok := patch["id"].(string); ok && strings.TrimSpace(value) != "" {
		adapter.ID = strings.TrimSpace(value)
	}
	if value, ok := patch["displayName"].(string); ok && value != "" {
		adapter.DisplayName = value
	}
	if value, ok := patch["groupName"].(string); ok {
		adapter.GroupName = value
	}
	if value, ok := patch["type"].(string); ok && value != "" {
		adapter.Type = value
	}
	if value, ok := patch["supplierID"].(string); ok {
		adapter.SupplierID = value
	}
	if value, ok := patch["protocolMode"].(string); ok && value != "" {
		adapter.ProtocolMode = value
	}
	if value, ok := patch["baseURL"].(string); ok && value != "" {
		adapter.BaseURL = value
	}
	if value, ok := patch["modelID"].(string); ok && value != "" {
		adapter.ModelID = value
	}
	if value, ok := patch["reasoningEffort"].(string); ok && value != "" {
		adapter.ReasoningEffort = value
	}
	if value, ok := patch["openAIEndpoint"].(string); ok && value != "" {
		adapter.OpenAIEndpoint = value
	}
	if value, ok := patch["openAIServiceTier"].(string); ok {
		adapter.OpenAIServiceTier = value
	}
	if value, ok := patch["anthropicThinkingEffort"].(string); ok && value != "" {
		adapter.AnthropicThinkingEffort = value
	}
	if value, ok := patch["contextWindowTokens"].(float64); ok {
		adapter.ContextWindowTokens = int(value)
	}
	if value, ok := patch["maxCompletionTokens"].(float64); ok {
		adapter.MaxCompletionTokens = int(value)
	}
	if value, ok := patch["anthropicMaxTokens"].(float64); ok {
		adapter.AnthropicMaxTokens = int(value)
	}
	if value, ok := patch["thinkingBudgetTokens"].(float64); ok {
		adapter.ThinkingBudgetTokens = int(value)
	}
	if value, ok := patch["fastMode"].(bool); ok {
		adapter.FastMode = value
	}
	if value, ok := patch["customHeadersEnabled"].(bool); ok {
		adapter.CustomHeadersEnabled = value
	}
	if value, ok := patch["pricing"]; ok && value != nil {
		if encoded, err := json.Marshal(value); err == nil {
			var pricing serverconfig.ModelPricing
			if err := json.Unmarshal(encoded, &pricing); err == nil {
				adapter.Pricing = &pricing
			}
		}
	}
}

func containsSecret(raw []byte) bool {
	lower := strings.ToLower(string(raw))
	for _, banned := range []string{"apikey", "access_token", "refresh_token", "cookie", "authorization", "balanceaccesstoken"} {
		if strings.Contains(strings.ReplaceAll(lower, "\"", ""), banned) && strings.Contains(lower, `"`+banned) {
			return true
		}
	}
	return strings.Contains(lower, `"apiKey"`) || strings.Contains(lower, `"api_key"`) || strings.Contains(lower, `"balanceAccessToken"`)
}
