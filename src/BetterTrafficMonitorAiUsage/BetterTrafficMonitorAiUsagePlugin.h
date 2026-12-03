#pragma once

#include "UsageCoreAdapter.h"
// Upstream ABI stubs intentionally name unused parameters. Keep this exception
// limited to that unchanged vendor header; all plugin code retains /W4 /WX.
#pragma warning(push)
#pragma warning(disable: 4100)
#include "PluginInterface.h"
#pragma warning(pop)

class CClaudeUsageItem : public IPluginItem
{
public:
    explicit CClaudeUsageItem(UsageWindow window);

    const wchar_t* GetItemName() const override;
    const wchar_t* GetItemId() const override;
    const wchar_t* GetItemLableText() const override;
    const wchar_t* GetItemValueText() const override;
    const wchar_t* GetItemValueSampleText() const override;
    bool IsCustomDraw() const override;
    int GetItemWidth() const override;
    int GetItemWidthEx(void* hDC) const override;
    void DrawItem(void* hDC, int x, int y, int w, int h, bool dark_mode) override;

private:
    UsageWindow m_window;
    mutable std::wstring m_value_text_cache;
};

class CCodexUsageItem : public IPluginItem
{
public:
    explicit CCodexUsageItem(UsageWindow window);

    const wchar_t* GetItemName() const override;
    const wchar_t* GetItemId() const override;
    const wchar_t* GetItemLableText() const override;
    const wchar_t* GetItemValueText() const override;
    const wchar_t* GetItemValueSampleText() const override;
    bool IsCustomDraw() const override;
    int GetItemWidth() const override;
    int GetItemWidthEx(void* hDC) const override;
    void DrawItem(void* hDC, int x, int y, int w, int h, bool dark_mode) override;

private:
    UsageWindow m_window;
    mutable std::wstring m_value_text_cache;
};

class CZCodeUsageItem : public IPluginItem
{
public:
    explicit CZCodeUsageItem(UsageWindow window);

    const wchar_t* GetItemName() const override;
    const wchar_t* GetItemId() const override;
    const wchar_t* GetItemLableText() const override;
    const wchar_t* GetItemValueText() const override;
    const wchar_t* GetItemValueSampleText() const override;
    bool IsCustomDraw() const override;
    int GetItemWidth() const override;
    int GetItemWidthEx(void* hDC) const override;
    void DrawItem(void* hDC, int x, int y, int w, int h, bool dark_mode) override;

private:
    UsageWindow m_window;
    mutable std::wstring m_value_text_cache;
};

class CKimiCodeUsageItem : public IPluginItem
{
public:
    explicit CKimiCodeUsageItem(UsageWindow window);

    const wchar_t* GetItemName() const override;
    const wchar_t* GetItemId() const override;
    const wchar_t* GetItemLableText() const override;
    const wchar_t* GetItemValueText() const override;
    const wchar_t* GetItemValueSampleText() const override;
    bool IsCustomDraw() const override;
    int GetItemWidth() const override;
    int GetItemWidthEx(void* hDC) const override;
    void DrawItem(void* hDC, int x, int y, int w, int h, bool dark_mode) override;

private:
    UsageWindow m_window;
    mutable std::wstring m_value_text_cache;
};

class CBetterTrafficMonitorAiUsagePlugin : public ITMPlugin
{
private:
    CBetterTrafficMonitorAiUsagePlugin() = default;

public:
    static CBetterTrafficMonitorAiUsagePlugin& Instance();

    IPluginItem* GetItem(int index) override;
    void OnInitialize(ITrafficMonitor* pApp) override;
    void DataRequired() override;
    OptionReturn ShowOptionsDialog(void* hParent) override;
    const wchar_t* GetInfo(PluginInfoIndex index) override;
    const wchar_t* GetTooltipInfo() override;

private:
    CClaudeUsageItem m_five_hour_item{ UsageWindow::Claude5h };
    CCodexUsageItem m_codex_seven_day_item{ UsageWindow::Codex7d };
    CZCodeUsageItem m_zcode_five_hour_item{ UsageWindow::ZCode5h };
    CKimiCodeUsageItem m_kimi_code_item{ UsageWindow::Kimi5h };
    std::wstring m_config_path;
    std::wstring m_tooltip_text_cache;
};

#ifdef __cplusplus
extern "C" {
#endif
    __declspec(dllexport) ITMPlugin* TMPluginGetInstance();
#ifdef __cplusplus
}
#endif
