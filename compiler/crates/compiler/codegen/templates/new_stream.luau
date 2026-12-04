local function NewStream(Capacity: number): Stream
	local End = HEADER + math.max(Capacity, 16) + END_SLACK
	local Stream = buffer.create(End)
	buffer.writeu32(Stream, HEADER_CURSOR, HEADER_BITS)
	buffer.writeu32(Stream, HEADER_LIMIT, (End - END_SLACK) * 8)
	buffer.writeu32(Stream, HEADER_TOP, End)
	buffer.writeu32(Stream, HEADER_INSTANCES, 0)
	buffer.writeu32(Stream, HEADER_MARK, 0)
	buffer.writeu32(Stream, HEADER_END, End)
	return Stream
end
