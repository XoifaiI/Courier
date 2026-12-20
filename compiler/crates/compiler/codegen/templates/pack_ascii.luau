local function PackAscii(Stream: buffer, At: number, Text: string, Length: number): boolean
	if Length == 0 then
		return true
	end
	local Scratch = ASCII_SCRATCH
	if ASCII_SCRATCH_LEN < Length + 8 then
		local Size = math.max(Length + 8, ASCII_SCRATCH_LEN * 2)
		Scratch = buffer.create(Size)
		ASCII_SCRATCH = Scratch
		ASCII_SCRATCH_LEN = Size
	end
	buffer.writestring(Scratch, 0, Text, Length)
	buffer.writef64(Scratch, Length, 0)
	local Seen = 0
	local Index = 0
	while Index + 8 <= Length do
		local W0 = buffer.readu32(Scratch, Index)
		local W1 = buffer.readu32(Scratch, Index + 4)
		Seen = bit32.bor(Seen, W0, W1)
		local Low = bit32.bor(
			bit32.band(W0, 0x7F),
			bit32.rshift(bit32.band(W0, 0x7F00), 1),
			bit32.rshift(bit32.band(W0, 0x7F0000), 2),
			bit32.rshift(bit32.band(W0, 0x7F000000), 3),
			bit32.lshift(W1, 28)
		)
		local High = bit32.bor(
			bit32.rshift(bit32.band(W1, 0x70), 4),
			bit32.rshift(bit32.band(W1, 0x7F00), 5),
			bit32.rshift(bit32.band(W1, 0x7F0000), 6),
			bit32.rshift(bit32.band(W1, 0x7F000000), 7)
		)
		buffer.writeu32(Stream, At, Low)
		buffer.writeu16(Stream, At + 4, High)
		buffer.writeu8(Stream, At + 6, bit32.rshift(High, 16))
		Index += 8
		At += 7
	end
	if Index < Length then
		local W0 = buffer.readu32(Scratch, Index)
		local W1 = buffer.readu32(Scratch, Index + 4)
		Seen = bit32.bor(Seen, W0, W1)
		local Low = bit32.bor(
			bit32.band(W0, 0x7F),
			bit32.rshift(bit32.band(W0, 0x7F00), 1),
			bit32.rshift(bit32.band(W0, 0x7F0000), 2),
			bit32.rshift(bit32.band(W0, 0x7F000000), 3),
			bit32.lshift(W1, 28)
		)
		local Rem = bit32.rshift(7 * (Length - Index) + 7, 3)
		if Rem >= 4 then
			buffer.writeu32(Stream, At, Low)
			if Rem > 4 then
				local High = bit32.bor(
					bit32.rshift(bit32.band(W1, 0x70), 4),
					bit32.rshift(bit32.band(W1, 0x7F00), 5),
					bit32.rshift(bit32.band(W1, 0x7F0000), 6),
					bit32.rshift(bit32.band(W1, 0x7F000000), 7)
				)
				if Rem >= 6 then
					buffer.writeu16(Stream, At + 4, High)
					if Rem == 7 then
						buffer.writeu8(Stream, At + 6, bit32.rshift(High, 16))
					end
				else
					buffer.writeu8(Stream, At + 4, High)
				end
			end
		elseif Rem >= 2 then
			buffer.writeu16(Stream, At, Low)
			if Rem == 3 then
				buffer.writeu8(Stream, At + 2, bit32.rshift(Low, 16))
			end
		else
			buffer.writeu8(Stream, At, Low)
		end
	end
	return bit32.band(Seen, 0x80808080) == 0
end
