use shisa_policy_model::PolicyModel;
use stateright::*;

fn main() {
    let checker = PolicyModel.checker().threads(8).spawn_bfs().join();
    println!(
        "explored {} unique states, max depth {}",
        checker.unique_state_count(),
        checker.max_depth()
    );
    checker.assert_properties();
    println!("all modeled invariants hold");
}
