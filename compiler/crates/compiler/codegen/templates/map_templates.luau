local MAP_TEMPLATES: { { [any]: any } } = setmetatable(table.create(32) :: { { [any]: any } }, {
	__index = function(Templates: { { [any]: any } }, Power: number): { [any]: any }
		local Template = {}
		for Index = 1, bit32.lshift(1, Power) do
			Template[-Index] = true
		end
		table.clear(Template)
		rawset(Templates, Power, Template)
		return Template
	end,
})
