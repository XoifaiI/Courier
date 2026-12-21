local function AppendTo(Stream: Stream, From: Stream)
	local Bits = buffer.readu32(From, HEADER_CURSOR) - HEADER_BITS
	local Mark = buffer.readu32(From, HEADER_MARK)
	local Lead = if Mark > 0 then Mark - 1 else Bits
	local Rest = if Mark > 0 then Bits - bit32.band(Lead + 7, 0xFFFFFFF8) else 0
	local FromTop = buffer.readu32(From, HEADER_TOP)
	local Bytes = buffer.readu32(From, HEADER_END) - FromTop
	local Cursor = buffer.readu32(Stream, HEADER_CURSOR)
	local Top = buffer.readu32(Stream, HEADER_TOP)
	local Body = if Mark > 0 then bit32.band(Cursor + Lead + 7, 0xFFFFFFF8) else Cursor + Bits
	if Body + Rest > (if Bytes > 0 then (Top - Bytes) * 8 - GAP else buffer.readu32(Stream, HEADER_LIMIT)) then
		Full(Stream, Lead, Rest, Mark > 0, Bytes)
		Cursor = buffer.readu32(Stream, HEADER_CURSOR)
		Top = buffer.readu32(Stream, HEADER_TOP)
		Body = if Mark > 0 then bit32.band(Cursor + Lead + 7, 0xFFFFFFF8) else Cursor + Bits
	end
	local Byte = Cursor // 8
	local Shift = bit32.band(Cursor, 7)
	local Multiplier = bit32.lshift(1, Shift)
	local Carry = bit32.band(buffer.readu8(Stream, Byte), Multiplier - 1)
	local Words = bit32.rshift(Lead + 31, 5)
	for Index = 0, Words - 1 do
		local Scaled = buffer.readu32(From, HEADER + Index * 4) * Multiplier
		local High = math.floor(Scaled * 2 ^ -32)
		buffer.writeu32(Stream, Byte + Index * 4, Scaled - High * 2 ^ 32 + Carry)
		Carry = High
	end
	if Shift + Lead > Words * 32 then
		buffer.writeu8(Stream, Byte + Words * 4, Carry)
	end
	if Mark > 0 then
		local Ended = Cursor + Lead
		local Kept = bit32.band(Ended, 7)
		if Kept > 0 then
			local Last = Ended // 8
			buffer.writeu8(Stream, Last, bit32.band(buffer.readu8(Stream, Last), bit32.lshift(1, Kept) - 1))
		end
		if Rest > 0 then
			local To8 = Body // 8
			local From8 = (HEADER_BITS + Bits - Rest) // 8
			local RestBytes = bit32.rshift(Rest + 7, 3)
			if RestBytes > INLINE_COPY_MAX then
				buffer.copy(Stream, To8, From, From8, RestBytes)
			elseif RestBytes >= 8 then
				local Offset = 0
				local End32 = RestBytes - 32
				while Offset <= End32 do
					Copy32(Stream, To8 + Offset, From, From8 + Offset)
					Offset += 32
				end
				local End8 = RestBytes - 8
				while Offset <= End8 do
					buffer.writef64(Stream, To8 + Offset, buffer.readf64(From, From8 + Offset))
					Offset += 8
				end
				if Offset < RestBytes then
					buffer.writef64(Stream, To8 + RestBytes - 8, buffer.readf64(From, From8 + RestBytes - 8))
				end
			elseif RestBytes >= 4 then
				buffer.writeu32(Stream, To8, buffer.readu32(From, From8))
				buffer.writeu32(Stream, To8 + RestBytes - 4, buffer.readu32(From, From8 + RestBytes - 4))
			elseif RestBytes >= 2 then
				buffer.writeu16(Stream, To8, buffer.readu16(From, From8))
				buffer.writeu8(Stream, To8 + RestBytes - 1, buffer.readu8(From, From8 + RestBytes - 1))
			else
				buffer.writeu8(Stream, To8, buffer.readu8(From, From8))
			end
		end
	end
	buffer.writeu32(Stream, HEADER_CURSOR, Body + Rest)
	if Bytes > 0 then
		Top -= Bytes
		if Bytes > INLINE_COPY_MAX then
			buffer.copy(Stream, Top, From, FromTop, Bytes)
		elseif Bytes >= 8 then
			local Offset = 0
			local End32 = Bytes - 32
			while Offset <= End32 do
				Copy32(Stream, Top + Offset, From, FromTop + Offset)
				Offset += 32
			end
			local End8 = Bytes - 8
			while Offset <= End8 do
				buffer.writef64(Stream, Top + Offset, buffer.readf64(From, FromTop + Offset))
				Offset += 8
			end
			if Offset < Bytes then
				buffer.writef64(Stream, Top + Bytes - 8, buffer.readf64(From, FromTop + Bytes - 8))
			end
		elseif Bytes >= 4 then
			buffer.writeu32(Stream, Top, buffer.readu32(From, FromTop))
			buffer.writeu32(Stream, Top + Bytes - 4, buffer.readu32(From, FromTop + Bytes - 4))
		elseif Bytes >= 2 then
			buffer.writeu16(Stream, Top, buffer.readu16(From, FromTop))
			buffer.writeu8(Stream, Top + Bytes - 1, buffer.readu8(From, FromTop + Bytes - 1))
		else
			buffer.writeu8(Stream, Top, buffer.readu8(From, FromTop))
		end
		buffer.writeu32(Stream, HEADER_TOP, Top)
		buffer.writeu32(Stream, HEADER_LIMIT, Top * 8 - GAP)
	end
	local Count = buffer.readu32(From, HEADER_INSTANCES)
	if Count > 0 then
		local Base = buffer.readu32(Stream, HEADER_INSTANCES)
		table.move(STREAM_INSTANCES[From], 1, Count, Base + 1, StreamInstances(Stream))
		buffer.writeu32(Stream, HEADER_INSTANCES, Base + Count)
	end
	if Mark > 0 and buffer.readu32(Stream, HEADER_MARK) == 0 then
		buffer.writeu32(Stream, HEADER_MARK, Cursor - HEADER_BITS + Lead + 1)
	end
end
