-- Reversión de 20261216120000_multicast_beta_access.sql: elimina SOLO lo que creó esa migración.
-- No toca pgcrypto (ya existía en Supabase) ni ningún objeto de TecniLauncher.
-- ¡Borra las invitaciones y activaciones de MultiCast! Las apps ya activadas siguen funcionando
-- sin conexión hasta que caduque su autorización, pero no podrán renovarla.
-- Ejecútalo con tools/apply-migration.mjs --rollback (comprueba la huella de TecniLauncher).

drop schema if exists multicast cascade;

do $$
begin
    if exists (select 1 from pg_roles where rolname = 'multicast_beta_api') then
        drop owned by multicast_beta_api;
        drop role multicast_beta_api;
    end if;
end $$;

-- historial de migraciones de la CLI (si existe)
do $$
begin
    if to_regclass('supabase_migrations.schema_migrations') is not null then
        delete from supabase_migrations.schema_migrations where version = '20261216120000';
    end if;
end $$;
