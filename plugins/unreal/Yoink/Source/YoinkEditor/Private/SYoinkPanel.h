// Copyright (C) 2026 Mihajlo Ciric, mihajlociric.com. GPL-3.0
#pragma once

#include "CoreMinimal.h"
#include "Widgets/SCompoundWidget.h"
#include "Widgets/Views/STileView.h"
#include "YoinkCli.h"

struct FSlateDynamicImageBrush;

struct FYoinkAsset
{
	FString Path;
	FString Name;
	FString Kind;
	FString Extension;
	TSharedPtr<FSlateDynamicImageBrush> Brush;
};

class SYoinkPanel : public SCompoundWidget
{
public:
	SLATE_BEGIN_ARGS(SYoinkPanel) {}
	SLATE_END_ARGS()

	void Construct(const FArguments& InArgs);
	virtual ~SYoinkPanel() override;

private:
	using FItem = TSharedPtr<FYoinkAsset>;

	void Search(bool bMore);
	void ShowResults(const FString& Json, int32 Offset);
	void Import(const TArray<FItem>& Assets, bool bMaterial);
	bool CanImportMaterial() const;
	TSharedRef<ITableRow> MakeTile(FItem Item, const TSharedRef<STableViewBase>& Owner);

	TSharedPtr<STileView<FItem>> Tiles;
	TArray<FItem> Items;
	FString Query;
	FString Type;
	FText Status;
	YoinkCli::FStop SearchStop = MakeShared<std::atomic<bool>>(false);
	int32 NextOffset = 0;
	bool bHasMore = false;
	bool bImporting = false;
};
