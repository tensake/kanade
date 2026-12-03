use aikyatchi::{LoadingSpinner, ProgressBar, SpinnerOptions};
use leptos::prelude::*;

#[component]
pub(super) fn TaskProgress(#[prop(optional)] compact: bool) -> impl IntoView {
    view! {
        <div class="task-progress" data-task-progress="" data-indeterminate="">
            <ProgressBar value=0.0 label="Task progress" class="task-progress-bar" />
            <LoadingSpinner label="Task progress" paused=true class="task-progress-spinner" />
            {compact.then(|| view! {
                <div class="task-progress-ring">
                    <LoadingSpinner label="Task progress" options=SpinnerOptions {
                        rounded: false,
                        timeline: vec![],
                        ..Default::default()
                    } />
                    <span data-task-percent="" aria-hidden="true"></span>
                </div>
            })}
        </div>
    }
}
