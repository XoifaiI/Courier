--!strict

--[=[
	Libraries: the facts about each library the runs can drive, and its adapter, which fires a
	test's payload and listens for it on the server. A library is available when its vendored copy
	exists (fetch.sh makes them) or it has none. Each entry holds:
	- Vendor: the folder under Vendor that holds the library, nil for the engine's own remotes.
	- Runtime: the child of ReplicatedStorage that holds the library's runtime, if it has one.
	- Generated: set for a library whose Vendor folder holds a generated Client and Server module,
	  with how the server's module is called to listen (Net[Test].On or Net[Test].SetCallback).
	  Adapter.GeneratedFolder wraps it, and the Serialize run loads the same folder.
	A library with no Generated has its own adapter module here, named for it, which says which
	tests it supports: its Tests list omits the tests it cannot send, and a run skips those.

	Return type: the Libraries module
	Example usage:
		local Library = Libraries.Load("Zap")
		Library.On("Booleans", Handler)
--]=]

local ReplicatedStorage = game:GetService("ReplicatedStorage")

local Adapter = require("@self/Adapter")

export type Library = Adapter.Library
export type Listen = Adapter.Listen

export type GeneratedFacts = {
	Folder: string,
	Listen: Listen,
}

type Entry = {
	Vendor: string?,
	Runtime: string?,
	Generated: { Listen: Listen }?,
}

local ROOT = assert(script.Parent, "Bench: Libraries has no parent")

local ENTRIES: { [string]: Entry } = {
	BitNet = { Vendor = "bitnet" },
	Blink = { Vendor = "blink", Generated = { Listen = "On" } },
	BlinkBlox = { Vendor = "blinkblox", Generated = { Listen = "On" } },
	ByteNet = { Vendor = "bytenet" },
	Courier = { Vendor = "net", Runtime = "Courier" },
	Lync = { Vendor = "lync" },
	NetRayCompile = { Vendor = "netraycompile", Generated = { Listen = "On" } },
	PakNet = { Vendor = "paknet" },
	QuickNet = { Vendor = "quicknet" },
	Roblox = {},
	Satset = { Vendor = "satset" },
	Squash = { Vendor = "squash" },
	VoidSentryUltimate = { Vendor = "voidsentryultimate" },
	Zap = { Vendor = "zap", Generated = { Listen = "SetCallback" } },
}

local Loaded: { [string]: Library } = {}

local function EntryOf(Name: string): Entry
	local Entry = ENTRIES[Name]
	if Entry == nil then
		error(`Bench: there is no library called {Name}`)
	end
	return Entry
end

local function VendorFolder(): Instance?
	return ROOT:FindFirstChild("Vendor")
end

local Libraries = {}

function Libraries.Available(): { string }
	local Vendor = VendorFolder()
	local Names = {}
	for Name, Entry in ENTRIES do
		if Entry.Vendor == nil or (Vendor and Vendor:FindFirstChild(Entry.Vendor)) then
			table.insert(Names, Name)
		end
	end
	table.sort(Names)
	return Names
end

function Libraries.Load(Name: string): Library
	local Library = Loaded[Name]
	if Library == nil then
		local Entry = EntryOf(Name)
		local Vendor = VendorFolder()
		if Entry.Generated and Entry.Vendor and Vendor then
			Library = Adapter.GeneratedFolder(Vendor:WaitForChild(Entry.Vendor), Entry.Generated.Listen)
		else
			local Module = require(script:WaitForChild(Name) :: ModuleScript) :: any
			Library = Module :: Library
		end
		Loaded[Name] = Library
	end
	return Library
end

function Libraries.Generated(Name: string): GeneratedFacts?
	local Entry = EntryOf(Name)
	if Entry.Generated == nil or Entry.Vendor == nil then
		return nil
	end
	return { Folder = Entry.Vendor, Listen = Entry.Generated.Listen }
end

function Libraries.Runtime(Name: string): Instance?
	local Runtime = EntryOf(Name).Runtime
	if Runtime == nil then
		return nil
	end
	return ReplicatedStorage:WaitForChild(Runtime)
end

function Libraries.Modules(Name: string): { string }
	local Entry = EntryOf(Name)
	local Out: { string } = {}
	local Own = script:FindFirstChild(Name)
	if Own then
		table.insert(Out, Own:GetFullName())
	end
	local Vendor = VendorFolder()
	if Entry.Vendor and Vendor then
		table.insert(Out, `{Vendor:GetFullName()}.{Entry.Vendor}`)
	end
	if Entry.Runtime then
		table.insert(Out, `{ReplicatedStorage.Name}.{Entry.Runtime}`)
	end
	return Out
end

return Libraries
