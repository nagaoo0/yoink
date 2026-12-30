// Copyright (C) 2026 Mihajlo Ciric, mihajlociric.com. GPL-3.0
#include "YoinkCli.h"

#include "Async/Async.h"
#include "Containers/Ticker.h"
#include "HAL/PlatformMisc.h"
#include "HAL/PlatformProcess.h"
#include "Misc/FileHelper.h"
#include "Misc/Paths.h"

static FString FromUtf8(const TArray<uint8>& Bytes)
{
	const FUTF8ToTCHAR Converted(reinterpret_cast<const ANSICHAR*>(Bytes.GetData()), Bytes.Num());
	FString Text;
	Text.AppendChars(Converted.Get(), Converted.Length());
	return Text;
}

static FString FindExe()
{
	FString Folder = FPlatformMisc::GetEnvironmentVariable(TEXT("YOINK_DATA"));
	if (Folder.IsEmpty())
	{
		Folder = FPlatformMisc::GetEnvironmentVariable(TEXT("LOCALAPPDATA")) / TEXT("Yoink");
	}
	TArray<uint8> Bytes;
	FFileHelper::LoadFileToArray(Bytes, *(Folder / TEXT("cli-path.txt")), FILEREAD_Silent);
	FString Exe = FromUtf8(Bytes);
	Exe.RemoveFromStart(TEXT("\xFEFF"));
	Exe.TrimStartAndEndInline();
	return FPaths::FileExists(Exe) ? Exe : FString();
}

// the rules of CommandLineToArgvW: backslashes only escape when a quote follows them
static FString Quote(const FString& Arg)
{
	FString Out = TEXT("\"");
	int32 Slashes = 0;
	for (const TCHAR Char : Arg)
	{
		if (Char == TEXT('\\'))
		{
			++Slashes;
			continue;
		}
		Out += FString::ChrN(Char == TEXT('"') ? Slashes * 2 + 1 : Slashes, TEXT('\\'));
		Out.AppendChar(Char);
		Slashes = 0;
	}
	return Out + FString::ChrN(Slashes * 2, TEXT('\\')) + TEXT("\"");
}

static void Drain(void* Pipe, TArray<uint8>& Out)
{
	TArray<uint8> Chunk;
	while (FPlatformProcess::ReadPipeToArray(Pipe, Chunk))
	{
		Out.Append(Chunk);
	}
}

static bool Execute(const TArray<FString>& Args, const YoinkCli::FStop& Stop, FString& Output)
{
	const FString Exe = FindExe();
	if (Exe.IsEmpty())
	{
		Output = TEXT("Yoink was not found. Start Yoink once, then try again.");
		return false;
	}
	FString Params;
	for (const FString& Arg : Args)
	{
		Params += Quote(Arg) + TEXT(" ");
	}

	void* OutRead = nullptr;
	void* OutWrite = nullptr;
	void* ErrRead = nullptr;
	void* ErrWrite = nullptr;
	FPlatformProcess::CreatePipe(OutRead, OutWrite);
	FPlatformProcess::CreatePipe(ErrRead, ErrWrite);
	FProcHandle Process = FPlatformProcess::CreateProc(*Exe, *Params, false, true, true, nullptr, 0, nullptr, OutWrite, nullptr, ErrWrite);

	TArray<uint8> Out;
	TArray<uint8> Err;
	int32 Code = -1;
	const bool bStarted = Process.IsValid();
	if (bStarted)
	{
		// both pipes are emptied as it runs, a full one would stall the cli
		while (FPlatformProcess::IsProcRunning(Process))
		{
			Drain(OutRead, Out);
			Drain(ErrRead, Err);
			if (*Stop)
			{
				FPlatformProcess::TerminateProc(Process);
			}
			FPlatformProcess::Sleep(0.01f);
		}
		Drain(OutRead, Out);
		Drain(ErrRead, Err);
		FPlatformProcess::GetProcReturnCode(Process, &Code);
		FPlatformProcess::CloseProc(Process);
	}
	FPlatformProcess::ClosePipe(OutRead, OutWrite);
	FPlatformProcess::ClosePipe(ErrRead, ErrWrite);

	if (Code == 0)
	{
		Output = FromUtf8(Out);
		return true;
	}
	Output = bStarted ? FromUtf8(Err).TrimStartAndEnd() : FString(TEXT("yoink-cli did not start"));
	Output.RemoveFromStart(TEXT("error: "));
	return false;
}

FString YoinkCli::ThumbFolder()
{
	return FPaths::Combine(FPlatformProcess::UserTempDir(), TEXT("yoink-unreal-thumbs"));
}

void YoinkCli::Run(TArray<FString> Args, FStop Stop, TFunction<void(bool bOk, FString Output)> Done)
{
	Async(EAsyncExecution::Thread, [Args = MoveTemp(Args), Stop, Done = MoveTemp(Done)]
	{
		FString Output;
		const bool bOk = Execute(Args, Stop, Output);
		// the ticker, not a task graph task: importing from inside one trips its recursion check
		FTSTicker::GetCoreTicker().AddTicker(FTickerDelegate::CreateLambda([Done, bOk, Output](float)
		{
			Done(bOk, Output);
			return false;
		}));
	});
}
