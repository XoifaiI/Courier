local function Fits(Stream: Stream, Bits: number, Bytes: number): boolean
	if Bytes > 0 then
		return buffer.readu32(Stream, HEADER_CURSOR) + Bits <= (buffer.readu32(Stream, HEADER_TOP) - Bytes) * 8 - GAP
	end
	return buffer.readu32(Stream, HEADER_CURSOR) + Bits <= buffer.readu32(Stream, HEADER_LIMIT)
end
