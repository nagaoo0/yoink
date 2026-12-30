// Copyright (C) 2026 Mihajlo Ciric, mihajlociric.com. GPL-3.0
#include "SYoinkPanel.h"

#include "Async/Async.h"
#include "Brushes/SlateDynamicImageBrush.h"
#include "Containers/Ticker.h"
#include "ContentBrowserModule.h"
#include "Dom/JsonObject.h"
#include "Framework/Notifications/NotificationManager.h"
#include "HAL/FileManager.h"
#include "HAL/PlatformProcess.h"
#include "IContentBrowserSingleton.h"
#include "IPythonScriptPlugin.h"
#include "ImageCore.h"
#include "ImageUtils.h"
#include "Misc/FileHelper.h"
#include "Misc/Paths.h"
#include "Misc/ScopedSlowTask.h"
#include "Modules/ModuleManager.h"
#include "Serialization/JsonReader.h"
#include "Serialization/JsonSerializer.h"
#include "Widgets/Images/SImage.h"
#include "Widgets/Input/SButton.h"
#include "Widgets/Input/SSearchBox.h"
#include "Widgets/Input/SSegmentedControl.h"
#include "Widgets/Layout/SBox.h"
#include "Widgets/Layout/SScaleBox.h"
#include "Widgets/Notifications/SNotificationList.h"
#include "Widgets/SBoxPanel.h"
#include "Widgets/SOverlay.h"
#include "Widgets/Text/STextBlock.h"

static constexpr int32 PageSize = 100;

// what unreal can import, as UNREAL_TYPES in yoink's src/export.rs
static const TCHAR* UnrealTypes[] = {
	TEXT("fbx"), TEXT("obj"), TEXT("gltf"), TEXT("glb"), TEXT("usd"), TEXT("usda"), TEXT("usdc"), TEXT("usdz"),
	TEXT("abc"), TEXT("png"), TEXT("jpg"), TEXT("jpeg"), TEXT("tga"), TEXT("bmp"), TEXT("psd"), TEXT("exr"),
	TEXT("hdr"), TEXT("tif"), TEXT("tiff"), TEXT("dds"), TEXT("wav"), TEXT("ogg"), TEXT("flac"), TEXT("aif"),
	TEXT("aiff"), TEXT("mp3"), TEXT("uasset")
};

static void Notify(const FString& Message, bool bSuccess)
{
	FNotificationInfo Info(FText::FromString(Message));
	Info.ExpireDuration = 8.f;
	if (const TSharedPtr<SNotificationItem> Item = FSlateNotificationManager::Get().AddNotification(Info))
	{
		Item->SetCompletionState(bSuccess ? SNotificationItem::CS_Success : SNotificationItem::CS_Fail);
	}
}

// runs yoink's import script on what `stage` prepared, then tells how it went
static void ImportStaged(const FString& Json)
{
	TSharedPtr<FJsonObject> Staged;
	if (!FJsonSerializer::Deserialize(TJsonReaderFactory<>::Create(Json), Staged) || !Staged)
	{
		Notify(TEXT("Yoink gave an unreadable answer"), false);
		return;
	}

	FString Why = TEXT("Python is not available in this editor");
	IPythonScriptPlugin* Python = IPythonScriptPlugin::Get();
	if (Python && Python->IsPythonAvailable())
	{
		FScopedSlowTask Task(0.f, INVTEXT("Importing from Yoink"));
		Task.MakeDialog();
		FPythonCommandEx Command;
		Command.ExecutionMode = EPythonCommandExecutionMode::ExecuteFile;
		Command.Command = FString::Printf(TEXT("JOB_FILE = r\"%s\"\nexec(open(r\"%s\", encoding='utf-8').read())"),
			*Staged->GetStringField(TEXT("job")), *Staged->GetStringField(TEXT("script")));
		Python->ExecPythonCommandEx(Command);
		// of a traceback only the last line says what went wrong
		Why = Command.CommandResult.TrimEnd();
		int32 LineEnd;
		if (Why.FindLastChar(TEXT('\n'), LineEnd))
		{
			Why.RightChopInline(LineEnd + 1);
		}
	}

	FString Report;
	TArray<TSharedPtr<FJsonValue>> Rows;
	const bool bReported = FFileHelper::LoadFileToString(Report, *Staged->GetStringField(TEXT("report")), FFileHelper::EHashOptions::None, FILEREAD_Silent)
		&& FJsonSerializer::Deserialize(TJsonReaderFactory<>::Create(Report), Rows);

	for (const TCHAR* Field : { TEXT("folder"), TEXT("copies") })
	{
		const FString Folder = Staged->GetStringField(Field);
		if (FPaths::IsUnderDirectory(Folder, FPlatformProcess::UserTempDir()))
		{
			IFileManager::Get().DeleteDirectory(*Folder, false, true);
		}
	}
	if (!bReported)
	{
		Notify(TEXT("Unreal could not run the import: ") + Why, false);
		return;
	}

	int32 Done = 0;
	TArray<FString> There;
	TArray<FString> Incomplete;
	TArray<FString> Failed;
	TArray<FString> Folders;
	for (const TSharedPtr<FJsonValue>& Row : Rows)
	{
		// name, state, why
		const TArray<TSharedPtr<FJsonValue>>& Fields = Row->AsArray();
		const FString Name = Fields[0]->AsString();
		const FString State = Fields[1]->AsString();
		const FString Reason = Fields[2]->AsString();
		if (State == TEXT("done"))
		{
			++Done;
		}
		if (State == TEXT("there"))
		{
			There.Add(Name);
		}
		if (State == TEXT("done") || State == TEXT("there"))
		{
			// a package is named by its path, the rest went to /Game/Yoink
			Folders.AddUnique(Name.StartsWith(TEXT("/Game/")) ? FPaths::GetPath(Name) : FString(TEXT("/Game/Yoink")));
		}
		if (State == TEXT("failed"))
		{
			Failed.Add(FString::Printf(TEXT("%s (%s)"), *Name, *Reason));
		}
		// a material or package can arrive and still lack something
		else if (!Reason.IsEmpty())
		{
			Incomplete.Add(FString::Printf(TEXT("%s (%s)"), *Name, *Reason));
		}
	}

	FString Message = FString::Printf(TEXT("%d imported"), Done);
	if (There.Num())
	{
		Message += TEXT(". Already there, left as is: ") + FString::Join(There, TEXT(", "));
	}
	if (Incomplete.Num())
	{
		Message += TEXT(". Incomplete: ") + FString::Join(Incomplete, TEXT(", "));
	}
	if (Failed.Num())
	{
		Message += TEXT(". Failed: ") + FString::Join(Failed, TEXT(", "));
	}
	for (const TSharedPtr<FJsonValue>& Note : Staged->GetArrayField(TEXT("notes")))
	{
		Message += TEXT(". ") + Note->AsString();
	}
	Notify(Message, Failed.IsEmpty() && Incomplete.IsEmpty());

	if (Folders.Num())
	{
		FContentBrowserModule& Browser = FModuleManager::LoadModuleChecked<FContentBrowserModule>(TEXT("ContentBrowser"));
		Browser.Get().SyncBrowserToFolders(Folders);
	}
}

static void LoadThumb(const TSharedPtr<FYoinkAsset>& Asset, const FString& File)
{
	Async(EAsyncExecution::ThreadPool, [Weak = TWeakPtr<FYoinkAsset>(Asset), File]
	{
		FImage Source;
		if (!FImageUtils::LoadImage(*File, Source))
		{
			return;
		}
		const float Scale = FMath::Min(1.f, 256.f / FMath::Max(Source.SizeX, Source.SizeY));
		FImage Small;
		Source.ResizeTo(Small, FMath::Max(1, FMath::RoundToInt(Source.SizeX * Scale)),
			FMath::Max(1, FMath::RoundToInt(Source.SizeY * Scale)), ERawImageFormat::BGRA8, EGammaSpace::sRGB);

		// brushes can only be made on the game thread
		FTSTicker::GetCoreTicker().AddTicker(FTickerDelegate::CreateLambda(
			[Weak, Size = FVector2D(Small.SizeX, Small.SizeY), Pixels = TArray<uint8>(Small.RawData.GetData(), static_cast<int32>(Small.RawData.Num()))](float)
			{
				if (const TSharedPtr<FYoinkAsset> Pinned = Weak.Pin())
				{
					static int32 Serial = 0;
					Pinned->Brush = FSlateDynamicImageBrush::CreateWithImageData(FName(TEXT("YoinkThumb"), ++Serial), Size, Pixels);
				}
				return false;
			}));
	});
}

void SYoinkPanel::Construct(const FArguments& InArgs)
{
	ChildSlot
	[
		SNew(SVerticalBox)
		+ SVerticalBox::Slot().AutoHeight().Padding(4)
		[
			SNew(SHorizontalBox)
			+ SHorizontalBox::Slot().FillWidth(1).Padding(0, 0, 4, 0)
			[
				SNew(SSearchBox)
				.DelayChangeNotificationsWhileTyping(true)
				.OnTextChanged_Lambda([this](const FText& Text)
				{
					Query = Text.ToString();
					Search(false);
				})
			]
			+ SHorizontalBox::Slot().AutoWidth()
			[
				SNew(SSegmentedControl<FString>)
				.Value_Lambda([this] { return Type; })
				.OnValueChanged_Lambda([this](const FString& Value)
				{
					Type = Value;
					Search(false);
				})
				+ SSegmentedControl<FString>::Slot(TEXT("")).Text(INVTEXT("All"))
				+ SSegmentedControl<FString>::Slot(TEXT("model")).Text(INVTEXT("Models"))
				+ SSegmentedControl<FString>::Slot(TEXT("texture")).Text(INVTEXT("Textures"))
				+ SSegmentedControl<FString>::Slot(TEXT("audio")).Text(INVTEXT("Audio"))
			]
		]
		+ SVerticalBox::Slot().FillHeight(1)
		[
			SAssignNew(Tiles, STileView<FItem>)
			.ListItemsSource(&Items)
			.SelectionMode(ESelectionMode::Multi)
			.ItemWidth(144)
			.ItemHeight(160)
			.OnGenerateTile(this, &SYoinkPanel::MakeTile)
			.OnMouseButtonDoubleClick_Lambda([this](FItem Item) { Import({ Item }, false); })
		]
		+ SVerticalBox::Slot().AutoHeight().Padding(4)
		[
			SNew(SHorizontalBox)
			+ SHorizontalBox::Slot().FillWidth(1).VAlign(VAlign_Center)
			[
				SNew(STextBlock)
				.Text_Lambda([this] { return Status; })
				.AutoWrapText(true)
			]
			+ SHorizontalBox::Slot().AutoWidth().Padding(4, 0, 0, 0)
			[
				SNew(SButton)
				.Text(INVTEXT("Load more"))
				.Visibility_Lambda([this] { return bHasMore ? EVisibility::Visible : EVisibility::Collapsed; })
				.OnClicked_Lambda([this]
				{
					Search(true);
					return FReply::Handled();
				})
			]
			+ SHorizontalBox::Slot().AutoWidth().Padding(4, 0, 0, 0)
			[
				SNew(SButton)
				.Text(INVTEXT("Import as material"))
				.IsEnabled_Lambda([this] { return CanImportMaterial(); })
				.OnClicked_Lambda([this]
				{
					Import(Tiles->GetSelectedItems(), true);
					return FReply::Handled();
				})
			]
			+ SHorizontalBox::Slot().AutoWidth().Padding(4, 0, 0, 0)
			[
				SNew(SButton)
				.Text(INVTEXT("Import"))
				.IsEnabled_Lambda([this] { return !bImporting && Tiles->GetNumItemsSelected() > 0; })
				.OnClicked_Lambda([this]
				{
					Import(Tiles->GetSelectedItems(), false);
					return FReply::Handled();
				})
			]
		]
	];
	Search(false);
}

SYoinkPanel::~SYoinkPanel()
{
	*SearchStop = true;
}

void SYoinkPanel::Search(bool bMore)
{
	// a search reads the whole index, so one that is out of date must not run on
	*SearchStop = true;
	SearchStop = MakeShared<std::atomic<bool>>(false);

	const int32 Offset = bMore ? NextOffset : 0;
	TArray<FString> Args = { TEXT("search") };
	if (!Query.IsEmpty())
	{
		Args.Add(Query);
	}
	if (!Type.IsEmpty())
	{
		Args.Append({ TEXT("--type"), Type });
	}
	for (const TCHAR* Extension : UnrealTypes)
	{
		Args.Append({ TEXT("--ext"), Extension });
	}
	Args.Append({ TEXT("--limit"), FString::FromInt(PageSize), TEXT("--offset"), FString::FromInt(Offset),
		TEXT("--thumbs"), YoinkCli::ThumbFolder(), TEXT("--json") });

	bHasMore = false;
	Status = INVTEXT("Searching...");
	const TWeakPtr<SYoinkPanel> Weak = SharedThis(this);
	YoinkCli::Run(MoveTemp(Args), SearchStop, [Weak, Offset, Stop = SearchStop](bool bOk, FString Output)
	{
		const TSharedPtr<SYoinkPanel> Panel = Weak.Pin();
		if (!Panel || *Stop)
		{
			return;
		}
		if (bOk)
		{
			Panel->ShowResults(Output, Offset);
		}
		else
		{
			// tiles of an older search would not fit the words in the box
			if (Offset == 0)
			{
				Panel->Tiles->ClearSelection();
				Panel->Items.Reset();
				Panel->Tiles->RequestListRefresh();
			}
			Panel->bHasMore = Offset > 0;
			Panel->Status = FText::FromString(Output);
		}
	});
}

void SYoinkPanel::ShowResults(const FString& Json, int32 Offset)
{
	TSharedPtr<FJsonObject> Root;
	if (!FJsonSerializer::Deserialize(TJsonReaderFactory<>::Create(Json), Root) || !Root)
	{
		Status = INVTEXT("Yoink gave an unreadable answer");
		return;
	}
	if (Offset == 0)
	{
		Tiles->ClearSelection();
		Tiles->ScrollToTop();
		Items.Reset();
	}
	for (const TSharedPtr<FJsonValue>& Value : Root->GetArrayField(TEXT("files")))
	{
		const TSharedPtr<FJsonObject>& File = Value->AsObject();
		const FItem Item = MakeShared<FYoinkAsset>();
		Item->Path = File->GetStringField(TEXT("path"));
		Item->Name = File->GetStringField(TEXT("name"));
		Item->Kind = File->GetStringField(TEXT("kind"));
		Item->Extension = File->GetStringField(TEXT("extension"));
		FString Thumb;
		if (File->TryGetStringField(TEXT("thumb"), Thumb))
		{
			LoadThumb(Item, Thumb);
		}
		Items.Add(Item);
	}
	const int32 Total = static_cast<int32>(Root->GetNumberField(TEXT("total")));
	// not the number returned: the cli leaves out files that are gone from disk
	NextOffset = Offset + PageSize;
	bHasMore = NextOffset < Total;
	Status = FText::Format(INVTEXT("{0} of {1} files"), Items.Num(), Total);
	Tiles->RequestListRefresh();
}

void SYoinkPanel::Import(const TArray<FItem>& Assets, bool bMaterial)
{
	if (bImporting || Assets.IsEmpty())
	{
		return;
	}
	TArray<FString> Args = { TEXT("stage") };
	for (const FItem& Asset : Assets)
	{
		Args.Add(Asset->Path);
	}
	Args.Append({ TEXT("--to"), TEXT("unreal"), TEXT("--json") });
	if (bMaterial)
	{
		Args.Add(TEXT("--material"));
	}

	bImporting = true;
	const TWeakPtr<SYoinkPanel> Weak = SharedThis(this);
	// the import still happens if the panel is closed meanwhile
	YoinkCli::Run(MoveTemp(Args), MakeShared<std::atomic<bool>>(false), [Weak](bool bOk, FString Output)
	{
		if (bOk)
		{
			ImportStaged(Output);
		}
		else
		{
			Notify(Output, false);
		}
		if (const TSharedPtr<SYoinkPanel> Panel = Weak.Pin())
		{
			Panel->bImporting = false;
		}
	});
}

bool SYoinkPanel::CanImportMaterial() const
{
	const TArray<FItem> Selected = Tiles->GetSelectedItems();
	return !bImporting && !Selected.IsEmpty()
		&& !Selected.ContainsByPredicate([](const FItem& Item) { return Item->Kind != TEXT("Texture"); });
}

TSharedRef<ITableRow> SYoinkPanel::MakeTile(FItem Item, const TSharedRef<STableViewBase>& Owner)
{
	return SNew(STableRow<FItem>, Owner)
		.Padding(4)
		.ToolTipText(FText::FromString(Item->Path))
		[
			SNew(SVerticalBox)
			+ SVerticalBox::Slot().AutoHeight().HAlign(HAlign_Center)
			[
				SNew(SBox).WidthOverride(128).HeightOverride(128)
				[
					SNew(SOverlay)
					+ SOverlay::Slot()
					[
						SNew(SScaleBox).Stretch(EStretch::ScaleToFit)
						[
							SNew(SImage)
							.Image_Lambda([Item]() -> const FSlateBrush* { return Item->Brush.Get(); })
						]
					]
					+ SOverlay::Slot().HAlign(HAlign_Center).VAlign(VAlign_Center)
					[
						SNew(STextBlock)
						.Text(FText::FromString(Item->Extension.ToUpper()))
						.Visibility_Lambda([Item] { return Item->Brush ? EVisibility::Collapsed : EVisibility::Visible; })
					]
				]
			]
			+ SVerticalBox::Slot().AutoHeight()
			[
				SNew(STextBlock)
				.Text(FText::FromString(Item->Name))
				.OverflowPolicy(ETextOverflowPolicy::Ellipsis)
			]
		];
}
