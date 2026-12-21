local function Finish(Stream: Stream, Spare: buffer?): (buffer, { any }?)
	local Bits = buffer.readu32(Stream, HEADER_CURSOR) - HEADER_BITS
	local Top = buffer.readu32(Stream, HEADER_TOP)
	local End = buffer.readu32(Stream, HEADER_END)
	local Tail = End - Top
	local BitBytes = bit32.rshift(Bits + 7, 3)
	local Size = BitBytes + Tail
	local Frame = if Spare and buffer.len(Spare) == Size then Spare else buffer.create(Size)
	if BitBytes > INLINE_COPY_MAX then
		buffer.copy(Frame, 0, Stream, HEADER, BitBytes)
	elseif BitBytes >= 8 then
		local Offset = 0
		local End32 = BitBytes - 32
		while Offset <= End32 do
			Copy32(Frame, Offset, Stream, HEADER + Offset)
			Offset += 32
		end
		local End8 = BitBytes - 8
		while Offset <= End8 do
			buffer.writef64(Frame, Offset, buffer.readf64(Stream, HEADER + Offset))
			Offset += 8
		end
		if Offset < BitBytes then
			buffer.writef64(Frame, BitBytes - 8, buffer.readf64(Stream, HEADER + BitBytes - 8))
		end
	elseif BitBytes >= 4 then
		buffer.writeu32(Frame, 0, buffer.readu32(Stream, HEADER))
		buffer.writeu32(Frame, BitBytes - 4, buffer.readu32(Stream, HEADER + BitBytes - 4))
	elseif BitBytes >= 2 then
		buffer.writeu16(Frame, 0, buffer.readu16(Stream, HEADER))
		buffer.writeu8(Frame, BitBytes - 1, buffer.readu8(Stream, HEADER + BitBytes - 1))
	elseif BitBytes == 1 then
		buffer.writeu8(Frame, 0, buffer.readu8(Stream, HEADER))
	end
	local Last = bit32.rshift(Bits, 3)
	if Last < BitBytes then
		buffer.writeu8(Frame, Last, bit32.band(buffer.readu8(Frame, Last), bit32.rshift(255, 8 - bit32.band(Bits, 7))))
	end
	if Tail > 0 then
		if Tail > INLINE_COPY_MAX then
			buffer.copy(Frame, BitBytes, Stream, Top, Tail)
		elseif Tail >= 8 then
			local Offset = 0
			local End32 = Tail - 32
			while Offset <= End32 do
				Copy32(Frame, BitBytes + Offset, Stream, Top + Offset)
				Offset += 32
			end
			local End8 = Tail - 8
			while Offset <= End8 do
				buffer.writef64(Frame, BitBytes + Offset, buffer.readf64(Stream, Top + Offset))
				Offset += 8
			end
			if Offset < Tail then
				buffer.writef64(Frame, BitBytes + Tail - 8, buffer.readf64(Stream, Top + Tail - 8))
			end
		elseif Tail >= 4 then
			buffer.writeu32(Frame, BitBytes, buffer.readu32(Stream, Top))
			buffer.writeu32(Frame, BitBytes + Tail - 4, buffer.readu32(Stream, Top + Tail - 4))
		elseif Tail >= 2 then
			buffer.writeu16(Frame, BitBytes, buffer.readu16(Stream, Top))
			buffer.writeu8(Frame, BitBytes + Tail - 1, buffer.readu8(Stream, Top + Tail - 1))
		else
			buffer.writeu8(Frame, BitBytes, buffer.readu8(Stream, Top))
		end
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
