package notify

type Triggerer interface {
	Trigger()
}

type Noop struct{}

func (Noop) Trigger() {}
