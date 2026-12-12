// module.go 负责把 forwarder service 装配成 legacy HTTP/Connect handler。
package forwarder

import (
	"net/http"

	"connectrpc.com/connect"

	modeladapter "cursor/internal/backend/agent/model"
	"cursor/internal/backend/delegation"
)

type Module struct {
	Service                  *Service
	LocalBidiHandler         http.Handler
	LocalRunSSE              http.Handler
	LocalRun                 http.Handler
	LocalRunPoll             http.Handler
	InferenceHandler         http.Handler
	AiHandler                http.Handler
	RepositoryServiceHandler http.Handler
	UploadServiceHandler     http.Handler
}

// NewModule 创建 forwarder 模块，并导出 Agent 双向流、轮询和旧版 SSE 处理器。
func NewModule(historyRoot string, channelService modeladapter.ChannelResolver) *Module {
	return NewModuleWithExecutorRegistry(historyRoot, channelService, nil)
}

func NewModuleWithExecutorRegistry(historyRoot string, channelService modeladapter.ChannelResolver, registry *delegation.ExecutorRegistry) *Module {
	service := NewServiceWithExecutorRegistry(historyRoot, channelService, registry)
	legacyBidiAppendProcedure := "/aiserver.v1.BidiService/BidiAppend"
	legacyRunSSEProcedure := "/agent.v1.AgentService/RunSSE"
	return &Module{
		Service:                  service,
		LocalBidiHandler:         connect.NewUnaryHandler(legacyBidiAppendProcedure, service.BidiAppend),
		LocalRunSSE:              NewLegacyRunSSEHandler(legacyRunSSEProcedure, service.RunSSE),
		LocalRun:                 connect.NewBidiStreamHandler("/agent.v1.AgentService/Run", service.run),
		LocalRunPoll:             connect.NewServerStreamHandler("/agent.v1.AgentService/RunPoll", service.runPoll),
		InferenceHandler:         newInferenceHandler(service),
		AiHandler:                newAIHandler(service),
		RepositoryServiceHandler: newRepositoryServiceHandler(service),
		UploadServiceHandler:     newUploadServiceHandler(service),
	}
}
