--!nocheck
-- Checks the runtime's coded counts against an encoder and decoder written bit by bit with
-- buffer.writebits and buffer.readbits. coded.rs writes Coded.luau beside this file: the
-- module's own WriteCoded and ReadCoded, taken from generated code. Each value is written at
-- every bit offset of a byte, into a buffer full of noise, and must come out the same bits as
-- the reference and read back to itself. Codes too long for 32 bits must be refused.

local Coded = require("./Coded")

local SIZE = 64

-- The code of Value with parameter K: the zeros, a one, then the bits of Value + 2^K below
-- its top bit, lowest first.
local function ReferenceWrite(Target: buffer, Cursor: number, Value: number, K: number): number
	local Shifted = Value + 2 ^ K
	local Top = 0
	while 2 ^ (Top + 1) <= Shifted do
		Top += 1
	end
	local Zeros = Top - K
	for _ = 1, Zeros do
		buffer.writebits(Target, Cursor, 1, 0)
		Cursor += 1
	end
	buffer.writebits(Target, Cursor, 1, 1)
	Cursor += 1
	local Low = Shifted - 2 ^ Top
	for Bit = 0, Top - 1 do
		buffer.writebits(Target, Cursor, 1, math.floor(Low / 2 ^ Bit) % 2)
		Cursor += 1
	end
	return Cursor
end

local function Noise(Target: buffer)
	for Index = 0, SIZE - 1 do
		buffer.writeu8(Target, Index, math.random(0, 255))
	end
end

local function SameBits(A: buffer, B: buffer, From: number, To: number): boolean
	for Bit = From, To - 1 do
		if buffer.readbits(A, Bit, 1) ~= buffer.readbits(B, Bit, 1) then
			return false
		end
	end
	return true
end

local Checked = 0

local function Check(Value: number, K: number, Offset: number)
	local Expected = buffer.create(SIZE)
	local Written = buffer.create(SIZE)
	Noise(Written)
	buffer.copy(Expected, 0, Written, 0, SIZE)
	local Start = 8 + Offset
	local End = ReferenceWrite(Expected, Start, Value, K)
	local Cursor = Coded.WriteCoded(Written, Start, Value, K)
	if Cursor ~= End or not SameBits(Expected, Written, 0, End) then
		error(`WriteCoded({Value}, K {K}) at bit {Start} wrote other bits than the reference, ending at {Cursor} not {End}`)
	end
	local Read, After = Coded.ReadCoded(Expected, Start, K)
	if Read ~= Value or After ~= End then
		error(`ReadCoded(K {K}) at bit {Start} read {Read} ending at {After}, not {Value} ending at {End}`)
	end
	Checked += 1
end

math.randomseed(1)
for K = 1, 8 do
	local Largest = 2 ^ 32 - 2 ^ K - 1
	for Value = 0, 300 do
		Check(Value, K, Value % 8)
	end
	for Top = K, 31 do
		for Offset = 0, 7 do
			local Low = 2 ^ Top - 2 ^ K
			local High = math.min(2 ^ (Top + 1) - 2 ^ K - 1, Largest)
			Check(Low, K, Offset)
			Check(High, K, Offset)
			Check(Low + math.floor(math.random() * (High - Low + 1)), K, Offset)
		end
	end
end

-- A run of zeros so long the code would pass 32 bits: refused with a negative count.
local Refused = 0
for K = 1, 8 do
	for Zeros = 32 - K, 40 do
		for Offset = 0, 7 do
			local Frame = buffer.create(SIZE)
			buffer.writebits(Frame, 8 + Offset + Zeros, 1, 1)
			local Read = Coded.ReadCoded(Frame, 8 + Offset, K)
			if Read >= 0 then
				error(`ReadCoded(K {K}) accepted {Zeros} zeros, reading {Read}`)
			end
			Refused += 1
		end
	end
end

print(`ok coded: {Checked} values matched the reference, {Refused} overlong codes refused`)
