package plugin

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"

	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/db"
	"github.com/phucle996/aurora-api-gateway/control-plane/internal/platform/httpx"
)

type Repository struct {
	pools *db.Pools
}

func NewRepository(pools *db.Pools) *Repository {
	return &Repository{pools: pools}
}

func (r *Repository) List(ctx context.Context, phaseFilter string) ([]Plugin, error) {
	rows, err := r.pools.Reader.QueryContext(ctx, `
		WITH filtered AS (
			SELECT id, kind, phase, config_json, etp_ids_json,
			       enabled, version, created_at, updated_at
			FROM plugins
			WHERE (? = '' OR phase = ?)
			ORDER BY phase ASC, id ASC
		)
		SELECT id, kind, phase, config_json, etp_ids_json,
		       enabled, version, created_at, updated_at
		FROM filtered
	`, phaseFilter, phaseFilter)
	if err != nil {
		return nil, httpx.Internal("list plugins", err)
	}
	defer rows.Close()

	out := make([]Plugin, 0)
	for rows.Next() {
		rec, err := scanRecord(rows)
		if err != nil {
			return nil, httpx.Internal("scan plugin", err)
		}
		out = append(out, toView(rec))
	}
	if err := rows.Err(); err != nil {
		return nil, httpx.Internal("iterate plugins", err)
	}
	return out, nil
}

func (r *Repository) GetByID(ctx context.Context, id string) (*Plugin, error) {
	row := r.pools.Reader.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id, kind, phase, config_json, etp_ids_json,
			       enabled, version, created_at, updated_at
			FROM plugins
			WHERE id = ?
		)
		SELECT id, kind, phase, config_json, etp_ids_json,
		       enabled, version, created_at, updated_at
		FROM target
	`, id)
	rec, err := scanRecord(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, httpx.NotFound("plugin_not_found", fmt.Sprintf("plugin %q not found", id))
	}
	if err != nil {
		return nil, httpx.Internal("get plugin", err)
	}
	v := toView(rec)
	return &v, nil
}

func (r *Repository) Create(ctx context.Context, in validatedInput) (*Plugin, error) {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	if _, err := checkWriteGuards(ctx, tx, in, false); err != nil {
		return nil, err
	}
	rec, err := execUpsert(ctx, tx, in)
	if err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, httpx.Internal("commit plugin create", err)
	}
	v := toView(rec)
	return &v, nil
}

func (r *Repository) Upsert(ctx context.Context, in validatedInput) (*Plugin, bool, error) {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return nil, false, httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	exists, err := checkWriteGuards(ctx, tx, in, true)
	if err != nil {
		return nil, false, err
	}
	rec, err := execUpsert(ctx, tx, in)
	if err != nil {
		return nil, false, err
	}
	if err := tx.Commit(); err != nil {
		return nil, false, httpx.Internal("commit plugin upsert", err)
	}
	v := toView(rec)
	return &v, !exists, nil
}

func checkWriteGuards(ctx context.Context, tx *sql.Tx, in validatedInput, allowUpdate bool) (bool, error) {
	etpIDsBytes, err := json.Marshal(in.ETPIDs)
	if err != nil {
		return false, httpx.Internal("marshal etp_ids", err)
	}
	allowedKindsBytes, err := json.Marshal(in.AllowedETPKinds)
	if err != nil {
		return false, httpx.Internal("marshal allowed_etp_kinds", err)
	}

	var exists int
	var prevPhase string
	var missingETPsJSON, incompatibleETPsJSON, attachedRoutesJSON string
	err = tx.QueryRowContext(ctx, `
		WITH existing AS (
			SELECT phase FROM plugins WHERE id = ?
		),
		req_etps AS (
			SELECT value AS etp_id FROM json_each(?)
		),
		allowed_kinds AS (
			SELECT value AS kind FROM json_each(?)
		),
		missing_etps AS (
			SELECT r.etp_id
			FROM req_etps r
			LEFT JOIN etps e ON e.id = r.etp_id
			WHERE e.id IS NULL
			ORDER BY r.etp_id ASC
		),
		bad_kind_etps AS (
			SELECT e.id || ':' || e.kind AS detail
			FROM req_etps r
			JOIN etps e ON e.id = r.etp_id
			WHERE (SELECT COUNT(1) FROM allowed_kinds) > 0
			  AND e.kind NOT IN (SELECT kind FROM allowed_kinds)
			ORDER BY e.id ASC
		),
		attached_routes AS (
			SELECT DISTINCT rt.id
			FROM routes rt
			WHERE EXISTS (SELECT 1 FROM json_each(rt.ingress_ids_json) j WHERE j.value = ?)
			   OR EXISTS (SELECT 1 FROM json_each(rt.egress_ids_json) j WHERE j.value = ?)
			ORDER BY rt.id ASC
		)
		SELECT (SELECT COUNT(1) FROM existing),
		       COALESCE((SELECT phase FROM existing LIMIT 1), ''),
		       COALESCE((SELECT json_group_array(etp_id) FROM missing_etps), '[]'),
		       COALESCE((SELECT json_group_array(detail) FROM bad_kind_etps), '[]'),
		       COALESCE((SELECT json_group_array(id) FROM attached_routes), '[]')
	`, in.ID, string(etpIDsBytes), string(allowedKindsBytes), in.ID, in.ID).Scan(
		&exists, &prevPhase, &missingETPsJSON, &incompatibleETPsJSON, &attachedRoutesJSON,
	)
	if err != nil {
		return false, httpx.Internal("check plugin write guards", err)
	}

	if !allowUpdate && exists > 0 {
		return true, httpx.Conflict("plugin_exists", fmt.Sprintf("plugin %q already exists", in.ID), nil)
	}

	var missingETPs []string
	_ = json.Unmarshal([]byte(missingETPsJSON), &missingETPs)
	if len(missingETPs) > 0 {
		return exists > 0, httpx.Validation("unknown_etp",
			fmt.Sprintf("plugin %q references missing etp(s): %v", in.ID, missingETPs))
	}

	var badKinds []string
	_ = json.Unmarshal([]byte(incompatibleETPsJSON), &badKinds)
	if len(badKinds) > 0 {
		return exists > 0, httpx.Validation("incompatible_etp_kind",
			fmt.Sprintf("plugin %q (kind %q) cannot bind ETP(s): %v", in.ID, in.Kind, badKinds))
	}

	if exists > 0 && prevPhase != "" && prevPhase != in.Phase {
		var attachedRoutes []string
		_ = json.Unmarshal([]byte(attachedRoutesJSON), &attachedRoutes)
		if len(attachedRoutes) > 0 {
			return true, httpx.Conflict("plugin_phase_change_conflict",
				fmt.Sprintf("cannot change plugin %q phase from %q to %q while attached to routes", in.ID, prevPhase, in.Phase),
				map[string]any{"routes": attachedRoutes},
			)
		}
	}

	return exists > 0, nil
}

func execUpsert(ctx context.Context, tx *sql.Tx, in validatedInput) (record, error) {
	cfgBytes, err := json.Marshal(in.Config)
	if err != nil {
		return record{}, httpx.Internal("marshal plugin config", err)
	}
	etpBytes, err := json.Marshal(in.ETPIDs)
	if err != nil {
		return record{}, httpx.Internal("marshal etp_ids", err)
	}
	now := db.NowUTC()

	row := tx.QueryRowContext(ctx, `
		INSERT INTO plugins (
			id, kind, phase, config_json, etp_ids_json,
			enabled, version, created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?)
		ON CONFLICT(id) DO UPDATE SET
			kind         = excluded.kind,
			phase        = excluded.phase,
			config_json  = excluded.config_json,
			etp_ids_json = excluded.etp_ids_json,
			enabled      = excluded.enabled,
			version      = plugins.version + 1,
			updated_at   = excluded.updated_at
		RETURNING id, kind, phase, config_json, etp_ids_json,
		          enabled, version, created_at, updated_at
	`, in.ID, in.Kind, in.Phase, string(cfgBytes), string(etpBytes), boolToInt(in.Enabled), now, now)

	rec, err := scanRecord(row)
	if err != nil {
		return record{}, httpx.Internal("upsert plugin", err)
	}
	return rec, nil
}

func (r *Repository) SetEnabled(ctx context.Context, id string, enabled bool) (*Plugin, error) {
	now := db.NowUTC()
	row := r.pools.Writer.QueryRowContext(ctx, `
		UPDATE plugins
		SET enabled = ?, version = version + 1, updated_at = ?
		WHERE id = ?
		RETURNING id, kind, phase, config_json, etp_ids_json,
		          enabled, version, created_at, updated_at
	`, boolToInt(enabled), now, id)
	rec, err := scanRecord(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, httpx.NotFound("plugin_not_found", fmt.Sprintf("plugin %q not found", id))
	}
	if err != nil {
		return nil, httpx.Internal("toggle plugin", err)
	}
	v := toView(rec)
	return &v, nil
}

func (r *Repository) Delete(ctx context.Context, id string) error {
	tx, err := r.pools.Writer.BeginTx(ctx, nil)
	if err != nil {
		return httpx.Internal("begin tx", err)
	}
	defer tx.Rollback()

	var exists int
	var routeRefsJSON string
	if err := tx.QueryRowContext(ctx, `
		WITH target AS (
			SELECT id FROM plugins WHERE id = ?
		),
		route_refs AS (
			SELECT DISTINCT r.id
			FROM routes r
			WHERE EXISTS (SELECT 1 FROM json_each(r.ingress_ids_json) j WHERE j.value = ?)
			   OR EXISTS (SELECT 1 FROM json_each(r.egress_ids_json) j WHERE j.value = ?)
			ORDER BY r.id ASC
		)
		SELECT (SELECT COUNT(1) FROM target),
		       COALESCE((SELECT json_group_array(id) FROM route_refs), '[]')
	`, id, id, id).Scan(&exists, &routeRefsJSON); err != nil {
		return httpx.Internal("check plugin delete guards", err)
	}
	if exists == 0 {
		return httpx.NotFound("plugin_not_found", fmt.Sprintf("plugin %q not found", id))
	}

	var routeRefs []string
	_ = json.Unmarshal([]byte(routeRefsJSON), &routeRefs)
	if len(routeRefs) > 0 {
		return httpx.Conflict("plugin_in_use",
			fmt.Sprintf("plugin %q is still attached to routes", id),
			map[string]any{"routes": routeRefs},
		)
	}

	if _, err := tx.ExecContext(ctx, `DELETE FROM plugins WHERE id = ?`, id); err != nil {
		return httpx.Internal("delete plugin", err)
	}
	if err := tx.Commit(); err != nil {
		return httpx.Internal("commit plugin delete", err)
	}
	return nil
}

type rowScanner interface {
	Scan(dest ...any) error
}

func scanRecord(s rowScanner) (record, error) {
	var rec record
	var en int
	err := s.Scan(
		&rec.ID, &rec.Kind, &rec.Phase, &rec.ConfigJSON, &rec.ETPIDsJSON,
		&en, &rec.Version, &rec.CreatedAt, &rec.UpdatedAt,
	)
	if err != nil {
		return record{}, err
	}
	rec.Enabled = en == 1
	return rec, nil
}

func toView(rec record) Plugin {
	cfg := map[string]any{}
	_ = json.Unmarshal([]byte(rec.ConfigJSON), &cfg)
	if cfg == nil {
		cfg = map[string]any{}
	}
	var etpIDs []string
	if rec.ETPIDsJSON != "" && rec.ETPIDsJSON != "[]" {
		_ = json.Unmarshal([]byte(rec.ETPIDsJSON), &etpIDs)
	}
	return Plugin{
		ID:        rec.ID,
		Kind:      rec.Kind,
		Phase:     rec.Phase,
		Config:    cfg,
		ETPIDs:    etpIDs,
		Enabled:   rec.Enabled,
		Version:   rec.Version,
		CreatedAt: rec.CreatedAt,
		UpdatedAt: rec.UpdatedAt,
	}
}

func boolToInt(v bool) int {
	if v {
		return 1
	}
	return 0
}
