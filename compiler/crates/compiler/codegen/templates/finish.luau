local function Finish(Stream: Stream, Spare: buffer?): (buffer, { any }?)
	local Bits = buffer.readu32(Stream, HEADER_CURSOR) - HEADER_BITS
	local Top = buffer.readu32(Stream, HEADER_TOP)
	local End = buffer.readu32(Stream, HEADER_END)
	local Tail = End - Top
	local BitBytes = bit32.rshift(Bits + 7, 3)
	local Size = BitBytes + Tail
	local Frame = if Spare and buffer.len(Spare) == Size then Spare else buffer.create(Size)
	buffer.copy(Frame, 0, Stream, HEADER, BitBytes)
	local Last = bit32.rshift(Bits, 3)
	if Last < BitBytes then
		buffer.writeu8(Frame, Last, bit32.band(buffer.readu8(Frame, Last), bit32.rshift(255, 8 - bit32.band(Bits, 7))))
	end
	if Tail > 0 then
		buffer.copy(Frame, BitBytes, Stream, Top, Tail)
	end
	buffer.writeu32(Stream, HEADER_CURSOR, HEADER_BITS)
	buffer.writeu32(Stream, HEADER_LIMIT, (End - END_SLACK) * 8)
	buffer.writeu32(Stream, HEADER_TOP, End)
	buffer.writeu32(Stream, HEADER_MARK, 0)
	local Count = buffer.readu32(Stream, HEADER_INSTANCES)
	if Count == 0 then
		return Frame, nil
	end
	buffer.writeu32(Stream, HEADER_INSTANCES, 0)
	local Instances = STREAM_INSTANCES[Stream]
	STREAM_INSTANCES[Stream] = nil
	for Index = #Instances, Count + 1, -1 do
		Instances[Index] = nil
	end
	return Frame, Instances
end
