-- Synthetic metadata for the Studio discovery walkthrough.
COPY public.ir_module_module (name, state) FROM stdin;
base	installed
x_example	installed
\.
COPY public.ir_model (model, transient) FROM stdin;
res.partner	f
x_example.site	f
\.
COPY public.ir_model_fields (model, name, ttype, required, relation) FROM stdin;
res.partner	id	integer	t	\N
res.partner	name	char	t	\N
res.partner	email	char	f	\N
res.partner	active	boolean	f	\N
x_example.site	id	integer	t	\N
x_example.site	name	char	t	\N
x_example.site	opened_on	date	f	\N
x_example.site	amount	float	f	\N
x_example.site	partner_id	many2one	t	res.partner
x_example.site	company_id	many2one	t	res.company
x_example.site	x_access_token	char	f	\N
\.
