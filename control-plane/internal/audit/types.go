package audit

type Actor struct {
	Type string
	ID   string
	Name string
}

type Entry struct {
	ID         int64  `json:"id"`
	ActorType  string `json:"actor_type"`
	ActorID    string `json:"actor_id"`
	ActorName  string `json:"actor_name"`
	Method     string `json:"method"`
	Path       string `json:"path"`
	Resource   string `json:"resource"`
	ResourceID string `json:"resource_id,omitempty"`
	Status     int    `json:"status"`
	ClientIP   string `json:"client_ip,omitempty"`
	RequestID  string `json:"request_id,omitempty"`
	CreatedAt  string `json:"created_at"`
}

type ListFilter struct {
	Limit    int
	Offset   int
	Resource string
	Actor    string
}
