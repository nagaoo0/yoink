// Copyright (C) 2026 Mihajlo Ciric, mihajlociric.com. GPL-3.0
#pragma once

#include "CoreMinimal.h"
#include <atomic>

namespace YoinkCli
{
	// where the cli writes thumbnails for us
	FString ThumbFolder();

	// set to true to end yoink-cli early
	using FStop = TSharedRef<std::atomic<bool>>;

	// runs yoink-cli in the background, Done is called on the game thread with stdout, or the error
	void Run(TArray<FString> Args, FStop Stop, TFunction<void(bool bOk, FString Output)> Done);
}
