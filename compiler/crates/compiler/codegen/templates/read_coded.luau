local function ReadCoded(Source: buffer, Cursor: number, Order: number): (number, number)
	local Window = Peek(Source, Cursor)
	local Zeros = bit32.countrz(Window)
	local PayloadBits = Zeros + Order
	local Total = Zeros + 1 + PayloadBits
	if Total <= WINDOW_BITS then
		return bit32.extract(Window, Zeros + 1, PayloadBits) + bit32.lshift(1, PayloadBits) - bit32.lshift(1, Order),
			Cursor + Total
	end
	return ReadCodedSlow(Source, Cursor, Order)
end
