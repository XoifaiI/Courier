local function NewStream(Capacity: number): Stream
	local End = HEADER + math.max(Capacity, 16) + 4
	local Stream = buffer.create(End)
	buffer.writeu32(Stream, 0, HEADER_BITS)
	buffer.writeu32(Stream, 4, (End - 4) * 8)
	buffer.writeu32(Stream, 8, End)
	buffer.writeu32(Stream, 12, 0)
	buffer.writeu32(Stream, 16, 0)
	buffer.writeu32(Stream, 20, End)
	return Stream
end
