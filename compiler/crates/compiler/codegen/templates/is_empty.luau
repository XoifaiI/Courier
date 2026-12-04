local function IsEmpty(Stream: Stream): boolean
	return buffer.readu32(Stream, HEADER_CURSOR) == HEADER_BITS
		and buffer.readu32(Stream, HEADER_TOP) == buffer.readu32(Stream, HEADER_END)
end
