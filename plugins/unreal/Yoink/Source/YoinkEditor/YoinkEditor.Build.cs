// Copyright (C) 2026 Mihajlo Ciric, mihajlociric.com. GPL-3.0
using UnrealBuildTool;

public class YoinkEditor : ModuleRules
{
	public YoinkEditor(ReadOnlyTargetRules Target) : base(Target)
	{
		PCHUsage = PCHUsageMode.UseExplicitOrSharedPCHs;

		PrivateDependencyModuleNames.AddRange(new string[]
		{
			"Core", "CoreUObject", "Engine", "Slate", "SlateCore", "InputCore", "ImageCore", "Json",
			"ContentBrowser", "PythonScriptPlugin", "WorkspaceMenuStructure"
		});
	}
}
