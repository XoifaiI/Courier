local function Broadcast(Like: Stream): Stream
	local Scratch = BROADCAST
	if buffer.len(Scratch) < buffer.len(Like) then
		Scratch = NewStream(StreamCapacity(Like))
		BROADCAST = Scratch
	end
	local End = buffer.len(Scratch)
	buffer.writeu32(Scratch, HEADER_CURSOR, HEADER_BITS)
	buffer.writeu32(Scratch, HEADER_LIMIT, (End - END_SLACK) * 8)
	buffer.writeu32(Scratch, HEADER_TOP, End)
	buffer.writeu32(Scratch, HEADER_INSTANCES, 0)
	buffer.writeu32(Scratch, HEADER_MARK, 0)
	return Scratch
end
