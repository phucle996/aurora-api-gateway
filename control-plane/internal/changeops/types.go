package changeops

import "encoding/json"

type Actor struct {
	ID         string
	Name       string
	CanWrite   bool
	CanApply   bool
}

type Commit struct {
	ID             string          `json:"id"`
	AuthorID       string          `json:"author_id"`
	AuthorName     string          `json:"author_name"`
	BaseGeneration uint64          `json:"base_generation"`
	Mode           string          `json:"mode"`
	Message        string          `json:"message"`
	Payload        json.RawMessage `json:"payload,omitempty"`
	PayloadHash    string          `json:"payload_hash"`
	Summary        string          `json:"summary"`
	CreatedAt      string          `json:"created_at"`
}

type CreateCommitRequest struct {
	Message string          `json:"message"`
	Mode    string          `json:"mode,omitempty"`
	Payload json.RawMessage `json:"payload"`
}

type PullRequest struct {
	ID                string          `json:"id"`
	Number            int64           `json:"number"`
	Title             string          `json:"title"`
	Description       string          `json:"description"`
	CommitID          string          `json:"commit_id"`
	AuthorID          string          `json:"author_id"`
	AuthorName        string          `json:"author_name"`
	BaseGeneration    uint64          `json:"base_generation"`
	Mode              string          `json:"mode"`
	Payload           json.RawMessage `json:"payload,omitempty"`
	PayloadHash       string          `json:"payload_hash"`
	Summary           string          `json:"summary"`
	Status            string          `json:"status"`
	ReviewerID        string          `json:"reviewer_id,omitempty"`
	ReviewerName      string          `json:"reviewer_name,omitempty"`
	ReviewNote        string          `json:"review_note,omitempty"`
	AppliedGeneration uint64          `json:"applied_generation,omitempty"`
	AppliedDiffJSON   string          `json:"-"`
	CommentCount      int             `json:"comment_count"`
	CreatedAt         string          `json:"created_at"`
	UpdatedAt         string          `json:"updated_at"`
	MergedAt          string          `json:"merged_at,omitempty"`
}

type PRComment struct {
	ID         int64  `json:"id"`
	PRID       string `json:"pr_id"`
	AuthorID   string `json:"author_id"`
	AuthorName string `json:"author_name"`
	Body       string `json:"body"`
	CreatedAt  string `json:"created_at"`
}

type DiffItem struct {
	Resource string          `json:"resource"`
	ID       string          `json:"id"`
	Action   string          `json:"action"` // "added" | "modified" | "removed"
	Before   json.RawMessage `json:"before,omitempty"`
	After    json.RawMessage `json:"after,omitempty"`
}

type DiffSummary struct {
	Added    int        `json:"added"`
	Modified int        `json:"modified"`
	Removed  int        `json:"removed"`
	Items    []DiffItem `json:"items"`
}

type PullRequestDetail struct {
	PullRequest
	LiveGeneration uint64      `json:"live_generation"`
	StaleBase      bool        `json:"stale_base"`
	Diff           DiffSummary `json:"diff"`
	Comments       []PRComment `json:"comments"`
}

type CreatePRRequest struct {
	CommitID    string `json:"commit_id"`
	Title       string `json:"title"`
	Description string `json:"description,omitempty"`
}

type CreateCommentRequest struct {
	Body string `json:"body"`
}

type ReviewActionRequest struct {
	ReviewNote string `json:"review_note,omitempty"`
}

type PreviewDiffRequest struct {
	Mode    string          `json:"mode,omitempty"`
	Payload json.RawMessage `json:"payload"`
}

type UpdatePRCommitRequest struct {
	CommitID string `json:"commit_id"`
}
