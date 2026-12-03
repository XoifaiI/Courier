local function IsEmpty(Stream: Stream): boolean
	return buffer.readu32(Stream, 0) == HEADER_BITS and buffer.readu32(Stream, 8) == buffer.readu32(Stream, 20)
end
