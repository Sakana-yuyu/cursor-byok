package main

import (
	"encoding/json"
	"encoding/xml"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"gopkg.in/yaml.v3"
)

func TestWindowsResourcesUseBuildVersion(t *testing.T) {
	src := filepath.Join("..", "..", "build", "windows")
	for _, version := range []string{"1.0.33", "12.34.65535", "0.9.1"} {
		t.Run(version, func(t *testing.T) {
			dir := t.TempDir()
			if err := writeWindowsResources(src, dir, version); err != nil {
				t.Fatal(err)
			}
			data, err := os.ReadFile(filepath.Join(dir, "info.json"))
			if err != nil {
				t.Fatal(err)
			}
			var got struct {
				Fixed map[string]string
				Info  map[string]map[string]string
			}
			if err := json.Unmarshal(data, &got); err != nil {
				t.Fatal(err)
			}
			if got.Fixed["product_version"] != version || got.Fixed["file_version"] != version || len(got.Info) == 0 {
				t.Fatalf("固定版本数据不一致 %v", got)
			}
			for lang, info := range got.Info {
				if info["FileVersion"] != version || info["ProductVersion"] != version || info["ProductName"] != "Cursor助手" || info["CompanyName"] != "Sakana" {
					t.Fatalf("文件属性不一致 %s %v", lang, info)
				}
			}
			data, err = os.ReadFile(filepath.Join(dir, "wails.exe.manifest"))
			if err != nil {
				t.Fatal(err)
			}
			var manifest struct {
				App struct {
					Version string `xml:"version,attr"`
				} `xml:"assemblyIdentity"`
				Controls struct {
					Version string `xml:"version,attr"`
				} `xml:"dependency>dependentAssembly>assemblyIdentity"`
			}
			if err := xml.Unmarshal(data, &manifest); err != nil {
				t.Fatal(err)
			}
			if manifest.App.Version != version+".0" || manifest.Controls.Version != "6.0.0.0" || !strings.Contains(string(data), "permonitorv2") {
				t.Fatalf("应用清单版本或兼容配置异常 %+v", manifest)
			}
		})
	}
}

func TestWindowsResourcesRejectInvalidVersion(t *testing.T) {
	src := filepath.Join("..", "..", "build", "windows")
	for _, v := range []string{"", "1.0", "1.0.1.2", "1.1.65536", "1.0.-1", "1.0.03", "1.0.3-rc1"} {
		dir := t.TempDir()
		if err := writeWindowsResources(src, dir, v); err == nil {
			t.Errorf("不应接受版本 %q", v)
		}
		if items, err := os.ReadDir(dir); err != nil || len(items) != 0 {
			t.Fatalf("版本无效时不应写入资源 %q", v)
		}
	}
}

func TestWindowsBuildEmbedsGeneratedResources(t *testing.T) {
	data, err := os.ReadFile(filepath.Join("..", "..", "build", "windows", "Taskfile.yml"))
	if err != nil {
		t.Fatal(err)
	}
	var tasks struct {
		Tasks map[string]struct {
			Cmds []yaml.Node
		}
	}
	if err := yaml.Unmarshal(data, &tasks); err != nil {
		t.Fatal(err)
	}
	cmds := tasks.Tasks["generate:syso"].Cmds
	if len(cmds) != 2 || !strings.Contains(cmds[0].Value, "windows-resources") || !strings.Contains(cmds[1].Value, "-info {{.RESOURCE_DIR}}/info.json") || !strings.Contains(cmds[1].Value, "-manifest {{.RESOURCE_DIR}}/wails.exe.manifest") {
		t.Fatal("Windows 构建必须先生成版本资源，再用同一目录的文件生成 syso")
	}
}
