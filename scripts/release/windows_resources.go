package main

import (
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
)

func runWindowsResources(args []string) {
	flags := flag.NewFlagSet("windows-resources", flag.ExitOnError)
	config := flags.String("config", "build/config.yml", "构建配置文件")
	out := flags.String("out", "", "当前架构的临时资源目录")
	_ = flags.Parse(args)
	if *out == "" {
		exitf("缺少 Windows 资源输出目录")
	}
	version, err := readVersion(*config)
	if err != nil {
		exitErr(err)
	}
	if err := writeWindowsResources(filepath.Join(filepath.Dir(*config), "windows"), *out, version); err != nil {
		exitErr(err)
	}
}

// 版本资源的每个数字只有 16 位。拒绝不完整的版本，避免资源生成工具静默截断。
func writeWindowsResources(src, out, version string) error {
	parts := strings.Split(version, ".")
	if len(parts) != 3 {
		return fmt.Errorf("Windows 需要三段发布版本，实际为 %q", version)
	}
	for _, part := range parts {
		n, err := strconv.ParseUint(part, 10, 16)
		if err != nil || strconv.FormatUint(n, 10) != part {
			return fmt.Errorf("Windows 版本段无效 %q", part)
		}
	}

	raw, err := os.ReadFile(filepath.Join(src, "info.json"))
	if err != nil {
		return err
	}
	var info struct {
		Fixed map[string]any               `json:"fixed"`
		Info  map[string]map[string]string `json:"info"`
	}
	if err := json.Unmarshal(raw, &info); err != nil {
		return err
	}
	if len(info.Info) == 0 {
		return fmt.Errorf("缺少 Windows 文件属性")
	}
	if info.Fixed == nil {
		info.Fixed = make(map[string]any)
	}
	info.Fixed["file_version"], info.Fixed["product_version"] = version, version
	for lang, fields := range info.Info {
		if fields == nil {
			return fmt.Errorf("缺少语言 %s 的文件属性", lang)
		}
		fields["FileVersion"], fields["ProductVersion"] = version, version
	}
	data, err := json.MarshalIndent(info, "", "\t")
	if err != nil {
		return err
	}

	// 只更新本程序的程序集标识。公共控件依赖仍需使用它自己的 6.0.0.0。
	manifest, err := os.ReadFile(filepath.Join(src, "wails.exe.manifest"))
	if err != nil {
		return err
	}
	app := regexp.MustCompile(`(<assemblyIdentity\b[^>]*\bname="com\.sakana\.cursor-byok"[^>]*\bversion=")[^"]+(")`)
	if len(app.FindAllIndex(manifest, 2)) != 1 {
		return fmt.Errorf("无法确定唯一的 Windows 应用标识")
	}
	manifest = app.ReplaceAll(manifest, []byte("${1}"+version+".0${2}"))
	if err := os.MkdirAll(out, 0o755); err != nil {
		return err
	}
	if err := os.WriteFile(filepath.Join(out, "info.json"), append(data, '\n'), 0o644); err != nil {
		return err
	}
	return os.WriteFile(filepath.Join(out, "wails.exe.manifest"), manifest, 0o644)
}
