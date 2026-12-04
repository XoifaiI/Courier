local function ReadCoded(Source: buffer, Cursor: number, Order: number): (number, number)
	local Window = Peek(Source, Cursor)
	local Zeros = bit32.countrz(Window)
	local PayloadBits = Zeros + Order
	if Zeros + 1 + PayloadBits <= WINDOW_BITS then
		return bit32.extract(Window, Zeros + 1, PayloadBits) + bit32.lshift(1, PayloadBits) - bit32.lshift(1, Order),
			Cursor + Zeros + 1 + PayloadBits
	end
	Zeros = 0
	while true do
		local Run = bit32.countrz(Peek(Source, Cursor + Zeros))
		if Run < WINDOW_BITS then
			Zeros += Run
			break
		end
		Zeros += WINDOW_BITS
		if Zeros > 31 then
			return -1, Cursor
		end
	end
	PayloadBits = Zeros + Order
	if PayloadBits > 31 then
		return -1, Cursor
	end
	Cursor += Zeros + 1
	local Value = 0
	local Got = 0
	while Got < PayloadBits do
		local Take = math.min(PayloadBits - Got, 16)
		Value = bit32.bor(Value, bit32.lshift(bit32.extract(Peek(Source, Cursor), 0, Take), Got))
		Cursor += Take
		Got += Take
	end
	return Value + bit32.lshift(1, PayloadBits) - bit32.lshift(1, Order), Cursor
end
