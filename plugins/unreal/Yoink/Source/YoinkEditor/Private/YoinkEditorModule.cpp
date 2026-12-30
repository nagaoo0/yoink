// Copyright (C) 2026 Mihajlo Ciric, mihajlociric.com. GPL-3.0
#include "Framework/Application/SlateApplication.h"
#include "Framework/Docking/TabManager.h"
#include "HAL/FileManager.h"
#include "Modules/ModuleManager.h"
#include "SYoinkPanel.h"
#include "Widgets/Docking/SDockTab.h"
#include "WorkspaceMenuStructure.h"
#include "WorkspaceMenuStructureModule.h"
#include "YoinkCli.h"

static const FName YoinkTab(TEXT("Yoink"));

class FYoinkEditorModule : public IModuleInterface
{
public:
	virtual void StartupModule() override
	{
		// thumbnails are decoded off the game thread, where modules can't be loaded
		FModuleManager::Get().LoadModuleChecked(TEXT("ImageWrapper"));

		FGlobalTabmanager::Get()->RegisterNomadTabSpawner(YoinkTab, FOnSpawnTab::CreateLambda([](const FSpawnTabArgs&)
			{
				return SNew(SDockTab)
					.TabRole(ETabRole::NomadTab)
					[
						SNew(SYoinkPanel)
					];
			}))
			.SetDisplayName(INVTEXT("Yoink"))
			.SetGroup(WorkspaceMenu::GetMenuStructure().GetLevelEditorCategory());
	}

	virtual void ShutdownModule() override
	{
		if (FSlateApplication::IsInitialized())
		{
			FGlobalTabmanager::Get()->UnregisterNomadTabSpawner(YoinkTab);
		}
		IFileManager::Get().DeleteDirectory(*YoinkCli::ThumbFolder(), false, true);
	}
};

IMPLEMENT_MODULE(FYoinkEditorModule, YoinkEditor)
