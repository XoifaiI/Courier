--!nocheck
-- Checks that the codec holds nothing large it does not need: when required, and between
-- calls. memory.rs writes the codec module beside this file as Codec.luau.
--
-- Each check measures the heap after a full collection, does something large once, drops
-- everything it made and collects again: what is still held is what the codec kept.

-- What may stay: the tables and buffers the codec reuses, at their usual sizes.
local ALLOWED_KB = 64

-- The module's code, functions and constants, which a codec of this schema needs about 46 KB
-- for. A map's templates, 65 KB up to 1,024 entries, are made when a map first needs them.
local REQUIRED_KB = 56

local function HeapKB(): number
	collectgarbage("collect")
	collectgarbage("collect")
	return collectgarbage("count")
end

local BeforeRequire = HeapKB()
local Codec = require("./Codec")
local Required = HeapKB() - BeforeRequire
if Required > REQUIRED_KB then
	error(`requiring the codec took {math.floor(Required)} KB`)
end

-- Runs in a thread of its own: native code leaves the values it was using in stack slots the
-- collector still reads, so run in the caller's thread, the harness itself would keep them.
local function Check(What: string, Run: () -> ())
	local Before = HeapKB()
	coroutine.wrap(Run)()
	local Kept = HeapKB() - Before
	if Kept > ALLOWED_KB then
		error(`{What} left {math.floor(Kept)} KB alive`)
	end
end

-- Strings gathered for one table.concat: 2,000 of 1,000 bytes are 2 MB the scratch table must
-- not hold once they are written.
Check("writing 2,000 long strings", function()
	local Names = table.create(2000)
	for Index = 1, 2000 do
		Names[Index] = string.rep("x", 996) .. string.format("%04d", Index)
	end
	local Stream = Codec.NewStream(2100000)
	Codec.Write.Names(Stream, Names)
	Codec.Finish(Stream)
end)

-- The same strings for a stream too small: the writer gathers them, then errors.
Check("failing to write 2,000 long strings", function()
	local Names = table.create(2000)
	for Index = 1, 2000 do
		Names[Index] = string.rep("y", 996) .. string.format("%04d", Index)
	end
	local Worked = pcall(Codec.Write.Names, Codec.NewStream(1000000), Names)
	assert(not Worked, "a message of 2 MB does not fit a stream of 1 MB")
end)

-- A frame of 2 MB: the reader copies it into a scratch buffer that grows to fit, and must not
-- keep one that large for the frames after.
Check("reading a frame of 2 MB", function()
	local Names = table.create(2000)
	for Index = 1, 2000 do
		Names[Index] = string.rep("z", 996) .. string.format("%04d", Index)
	end
	local Stream = Codec.NewStream(2100000)
	Codec.Write.Names(Stream, Names)
	local Frame = Codec.Finish(Stream)
	local Got = 0
	Codec.ServerHandlers.Names = function(_, Items)
		Got = #Items
	end
	assert(Codec.ReadReliableOnServer(Frame, {}, nil), "the frame reads")
	assert(Got == 2000, "the handler got every string")
	Codec.ServerHandlers.Names = nil
end)

print("ok memory: the codec kept nothing large")
