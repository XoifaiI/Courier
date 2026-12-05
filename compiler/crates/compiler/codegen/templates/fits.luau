local function Fits(Stream: Stream, Lead: number, Rest: number, Aligned: boolean, Bytes: number): boolean
	local Cursor = buffer.readu32(Stream, HEADER_CURSOR)
	local Ends = (if Aligned then bit32.band(Cursor + Lead + 7, 0xFFFFFFF8) else Cursor + Lead) + Rest
	if Bytes > 0 then
		return Ends <= (buffer.readu32(Stream, HEADER_TOP) - Bytes) * 8 - GAP
	end
	return Ends <= buffer.readu32(Stream, HEADER_LIMIT)
end
