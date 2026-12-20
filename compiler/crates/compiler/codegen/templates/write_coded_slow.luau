local function WriteCodedSlow(Stream: Stream, Cursor: number, Low: number, Zeros: number, PayloadBits: number): number
	while Zeros > WINDOW_BITS - 1 do
		Cursor = AppendBits(Stream, Cursor, 0, WINDOW_BITS - 1)
		Zeros -= WINDOW_BITS - 1
	end
	Cursor = AppendBits(Stream, Cursor, bit32.lshift(1, Zeros), Zeros + 1)
	while PayloadBits > 0 do
		local Take = math.min(PayloadBits, 16)
		Cursor = AppendBits(Stream, Cursor, bit32.band(Low, bit32.lshift(1, Take) - 1), Take)
		Low = bit32.rshift(Low, Take)
		PayloadBits -= Take
	end
	return Cursor
end
