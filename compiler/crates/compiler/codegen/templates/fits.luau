local function Fits(Stream: Stream, Bits: number, Bytes: number): boolean
	if Bytes > 0 then
		return buffer.readu32(Stream, 0) + Bits <= (buffer.readu32(Stream, 8) - Bytes) * 8 - GAP
	end
	return buffer.readu32(Stream, 0) + Bits <= buffer.readu32(Stream, 4)
end
