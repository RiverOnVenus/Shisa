use shisa_policy_model::PolicyModel;
use shisa_policy_model::grace_unlock::GraceUnlockModel;
use stateright::*;

fn main() {
    let policy = PolicyModel.checker().threads(8).spawn_bfs().join();
    println!(
        "policy model: explored {} unique states, max depth {}",
        policy.unique_state_count(),
        policy.max_depth()
    );
    policy.assert_properties();

    let grace_unlock = GraceUnlockModel.checker().threads(8).spawn_bfs().join();
    println!(
        "grace/unlock-all model: explored {} unique states, max depth {}",
        grace_unlock.unique_state_count(),
        grace_unlock.max_depth()
    );
    grace_unlock.assert_properties();

    println!("all modeled invariants hold");
}
