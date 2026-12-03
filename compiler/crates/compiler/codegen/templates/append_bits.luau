local function AppendBits(Stream: Stream, Cursor: number, Value: number, Bits: number): number
	local Byte = bit32.rshift(Cursor, 3)
	local Shift = bit32.band(Cursor, 7)
	local Kept = bit32.band(buffer.readu8(Stream, Byte), bit32.rshift(255, 8 - Shift))
	buffer.writeu32(Stream, Byte, bit32.bor(Kept, bit32.lshift(Value, Shift)))
	return Cursor + Bits
end
