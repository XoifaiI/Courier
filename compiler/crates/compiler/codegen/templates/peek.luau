local function Peek(Source: buffer, Cursor: number): number
	return bit32.rshift(buffer.readu32(Source, bit32.rshift(Cursor, 3)), bit32.band(Cursor, 7))
end
