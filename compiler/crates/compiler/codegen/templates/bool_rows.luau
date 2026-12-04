local BOOL_ROWS: { { boolean } }? = table.create(256) :: any
do
	local Rows = BOOL_ROWS :: { { boolean } }
	for Byte = 0, 255 do
		local Row: { boolean } = table.create(8) :: any
		for Bit = 0, 7 do
			Row[Bit + 1] = bit32.btest(Byte, bit32.lshift(1, Bit))
		end
		Rows[Byte] = table.freeze(Row)
	end
	@native
	local function ByBits(Source: buffer, List: { boolean })
		for Step = 1, 128 do
			local Bits = buffer.readu8(Source, Step - 1)
			local Last = Step * 8
			List[Last - 7] = bit32.btest(Bits, 0x1)
			List[Last - 6] = bit32.btest(Bits, 0x2)
			List[Last - 5] = bit32.btest(Bits, 0x4)
			List[Last - 4] = bit32.btest(Bits, 0x8)
			List[Last - 3] = bit32.btest(Bits, 0x10)
			List[Last - 2] = bit32.btest(Bits, 0x20)
			List[Last - 1] = bit32.btest(Bits, 0x40)
			List[Last] = bit32.btest(Bits, 0x80)
		end
	end
	@native
	local function ByRows(Source: buffer, List: { boolean })
		for Step = 1, 128 do
			table.move(Rows[buffer.readu8(Source, Step - 1)], 1, 8, Step * 8 - 7, List)
		end
	end
	local Probe = buffer.create(128)
	for Byte = 0, 127 do
		buffer.writeu8(Probe, Byte, Byte * 37 % 256)
	end
	local List = table.create(1024, false)
	local Bits, ByRow = math.huge, math.huge
	for _ = 1, 8 do
		local Before = os.clock()
		ByBits(Probe, List)
		local Between = os.clock()
		ByRows(Probe, List)
		local After = os.clock()
		Bits = math.min(Bits, Between - Before)
		ByRow = math.min(ByRow, After - Between)
	end
	if Bits <= ByRow then
		BOOL_ROWS = nil
	end
end
