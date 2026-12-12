package forwarder

import (
	"context"
	"errors"
	"strings"

	"connectrpc.com/connect"
	"google.golang.org/protobuf/proto"

	ai "cursor/gen/aiserverv1"
)

const maxInferenceSubagentModels = 256

// Task 工具从握手读取模型和子代理覆盖项。固定本地渠道时，主模型与子代理共用该渠道，
// 仍然尊重用户停用的子代理。跟随客户端时，只声明能在本机解析的已启用模型。
func (service *Service) runInferenceModel(ctx context.Context, run *ai.RunInferenceRunRequest) (inferenceModel, error) {
	parent, err := service.chatInferenceModel(ctx, run.GetRequestedModel(), run.GetConversationId())
	if err != nil {
		return inferenceModel{}, err
	}
	if len(run.SelectedSubagentModels)+len(run.SubagentModelOverrides) > maxInferenceSubagentModels {
		return inferenceModel{}, connect.NewError(connect.CodeResourceExhausted, errors.New("子代理模型设置过多"))
	}
	id := parent.requested.ModelId
	cfg := &ai.RunInferenceSubagentModelConfig{
		ForcePolicy: "none", ParentRequestedModelName: id, ParentMaxMode: parent.requested.MaxMode,
		Models: []*ai.RunInferenceSubagentModelPolicy{{Slug: id, Advertised: true, Valid: true}},
	}
	parent.subagents = cfg
	parent.subagentRequests = make(map[string]*ai.InferenceRequestedModel)
	if parent.pinned {
		cfg.ForcePolicy = "parent_pin"
		cfg.ForceModelId = proto.String(id)
	}
	models := map[string]*ai.RunInferenceSubagentModelPolicy{id: cfg.Models[0]}
	candidate := func(request *ai.InferenceRequestedModel) string {
		ref := strings.TrimSpace(request.GetModelId())
		if ref == "" {
			return ""
		}
		if policy := models[ref]; policy != nil {
			return policy.Slug
		}
		m, err := service.resolveInferenceModel(ctx, request, false)
		if err != nil {
			return ""
		}
		slug := m.requested.ModelId
		policy := models[slug]
		if policy == nil {
			policy = &ai.RunInferenceSubagentModelPolicy{Slug: slug, Advertised: true, Valid: true}
			models[slug] = policy
			cfg.Models = append(cfg.Models, policy)
		}
		if ref != slug {
			policy.LegacyAliases = append(policy.LegacyAliases, ref)
			models[ref] = policy
		}
		return slug
	}
	if !parent.pinned {
		for _, m := range run.SelectedSubagentModels {
			candidate(m)
		}
	}
	for _, override := range run.SubagentModelOverrides {
		name := strings.TrimSpace(override.GetSubagentType())
		if name == "" {
			continue
		}
		entry := &ai.RunInferenceResolvedSubagentModelOverride{SubagentType: name, Kind: "inherit"}
		switch override.Selection.(type) {
		case *ai.RunInferenceSubagentModelOverride_Disabled:
			entry.Kind = "disabled"
		case *ai.RunInferenceSubagentModelOverride_Inherit:
		case *ai.RunInferenceSubagentModelOverride_Model:
			if !parent.pinned {
				if slug := candidate(override.GetModel()); slug != "" {
					entry.Kind, entry.ModelId = "model", proto.String(slug)
					// 同一渠道可在不同子代理上使用不同的上下文和推理档位。
					request := proto.CloneOf(override.GetModel())
					request.ModelId = slug
					parent.subagentRequests[name] = request
				} else {
					entry.Kind = "disabled"
				}
			}
		default:
			continue
		}
		cfg.Overrides = append(cfg.Overrides, entry)
	}
	return parent, nil
}

// 客户端可以缓存工具描述，实际调用仍要按本轮的有效策略复核。重复设置与客户端一样以最后一项为准。
func (m inferenceModel) invocationSelection(req *ai.InferenceStreamRequest, run *ai.RunInferenceRunRequest) (*ai.InferenceRequestedModel, error) {
	name := firstNonEmpty(strings.TrimSpace(req.GetSubagentType()), strings.TrimSpace(run.GetSubagentTypeName()))
	if name != "" {
		rules := m.subagents.GetOverrides()
		for i := len(rules) - 1; i >= 0; i-- {
			rule := rules[i]
			if rule.SubagentType != name {
				continue
			}
			switch rule.Kind {
			case "disabled":
				return nil, connect.NewError(connect.CodeFailedPrecondition, errors.New("子代理已停用或所选模型不可用"))
			case "inherit":
				return m.requested, nil
			case "model":
				return m.subagentRequests[name], nil
			}
		}
	}
	return req.GetRequestedModel(), nil
}
