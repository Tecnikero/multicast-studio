-- Huella de todo lo que NO es de MultiCast (solo catálogo; no lee datos de usuarios).
-- Se calcula antes y después de aplicar o revertir la migración de MultiCast: debe coincidir.
-- Una fila por categoría: número de elementos y md5 de su definición ordenada.
with
excl as (select 'multicast'::text as schema_name, 'multicast_beta_api'::text as role_name),
tables as (
  select n.nspname || '.' || c.relname || ':' || c.relkind::text || ':' || c.relrowsecurity || ':' || c.relforcerowsecurity
         || ':' || coalesce(c.relacl::text, '') as d
  from pg_class c join pg_namespace n on n.oid = c.relnamespace
  where n.nspname not in ('pg_catalog', 'information_schema', 'pg_toast') and n.nspname not like 'pg_temp%'
    and n.nspname <> (select schema_name from excl) and c.relkind in ('r', 'v', 'm', 'p', 'f', 'S')
),
columns as (
  select n.nspname || '.' || c.relname || '.' || a.attname || ':' || format_type(a.atttypid, a.atttypmod) || ':' || a.attnotnull
         || ':' || coalesce(pg_get_expr(ad.adbin, ad.adrelid), '') || ':' || coalesce(a.attacl::text, '') as d
  from pg_attribute a join pg_class c on c.oid = a.attrelid join pg_namespace n on n.oid = c.relnamespace
  left join pg_attrdef ad on ad.adrelid = a.attrelid and ad.adnum = a.attnum
  where a.attnum > 0 and not a.attisdropped and c.relkind in ('r', 'v', 'm', 'p')
    and n.nspname in ('public', 'auth', 'storage') 
),
constraints as (
  select conrelid::regclass::text || ':' || conname || ':' || pg_get_constraintdef(oid) as d
  from pg_constraint where connamespace in (select oid from pg_namespace where nspname in ('public', 'auth', 'storage'))
),
indexes as (
  select schemaname || '.' || indexname || ':' || indexdef as d from pg_indexes where schemaname in ('public', 'auth', 'storage')
),
policies as (
  select schemaname || '.' || tablename || '.' || policyname || ':' || permissive || ':' || array_to_string(roles, ',') || ':' || cmd
         || ':' || coalesce(qual, '') || ':' || coalesce(with_check, '') as d
  from pg_policies where schemaname <> (select schema_name from excl)
),
functions as (
  select n.nspname || '.' || p.proname || '(' || pg_get_function_identity_arguments(p.oid) || '):' || p.prosecdef || ':'
         || coalesce(p.proacl::text, '') || ':' || coalesce(array_to_string(p.proconfig, ','), '') || ':' || md5(p.prosrc) as d
  from pg_proc p join pg_namespace n on n.oid = p.pronamespace
  where n.nspname in ('public', 'auth', 'storage', 'extensions', 'graphql_public', 'vault')
),
triggers as (
  select tgrelid::regclass::text || ':' || tgname || ':' || tgenabled::text || ':' || tgfoid::regproc::text as d
  from pg_trigger t join pg_class c on c.oid = t.tgrelid join pg_namespace n on n.oid = c.relnamespace
  where not tgisinternal and n.nspname <> (select schema_name from excl)
),
schemas as (
  select nspname || ':' || nspowner::regrole::text || ':' || coalesce(nspacl::text, '') as d
  from pg_namespace where nspname <> (select schema_name from excl) and nspname not like 'pg_temp%' and nspname not like 'pg_toast_temp%'
),
default_acls as (
  select coalesce(defaclnamespace::regnamespace::text, '*') || ':' || defaclrole::regrole::text || ':' || defaclobjtype::text || ':' || defaclacl::text as d
  from pg_default_acl
),
roles as (
  -- sin contraseñas: solo atributos y pertenencias
  select r.rolname || ':' || r.rolsuper || r.rolinherit || r.rolcreaterole || r.rolcreatedb || r.rolcanlogin || r.rolbypassrls
         || ':' || coalesce((select string_agg(g.rolname, ',' order by g.rolname) from pg_auth_members m join pg_roles g on g.oid = m.roleid where m.member = r.oid and g.rolname <> (select role_name from excl)), '') as d
  from pg_roles r where r.rolname <> (select role_name from excl)
),
extensions as (
  select extname || ':' || extversion || ':' || extnamespace::regnamespace::text as d from pg_extension
),
event_triggers as (
  select evtname || ':' || evtevent || ':' || evtenabled::text || ':' || evtfoid::regproc::text as d from pg_event_trigger
),
publications as (
  select p.pubname || ':' || coalesce(string_agg(pt.schemaname || '.' || pt.tablename, ',' order by pt.schemaname, pt.tablename), '') as d
  from pg_publication p left join pg_publication_tables pt on pt.pubname = p.pubname group by p.pubname
),
cats as (
  select 'tables' as cat, d from tables union all
  select 'columns', d from columns union all
  select 'constraints', d from constraints union all
  select 'indexes', d from indexes union all
  select 'policies', d from policies union all
  select 'functions', d from functions union all
  select 'triggers', d from triggers union all
  select 'schemas', d from schemas union all
  select 'default_acls', d from default_acls union all
  select 'roles', d from roles union all
  select 'extensions', d from extensions union all
  select 'event_triggers', d from event_triggers union all
  select 'publications', d from publications
)
select cat as categoria, count(*)::int as elementos, md5(string_agg(d, E'\n' order by d)) as huella
from cats group by cat order by cat;
