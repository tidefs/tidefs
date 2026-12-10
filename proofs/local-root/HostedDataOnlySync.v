From Stdlib Require Import Bool.

Inductive sync_kind := full | data_only.
Definition may_batch (head peer : sync_kind) :=
  match head, peer with full, full => true | _, _ => false end.
Definition can_ack (prepared final_result : bool) := prepared && final_result.

Theorem one_data_only_ticket : forall peer, may_batch data_only peer = false.
Proof. reflexivity. Qed.
Theorem no_reply_on_preparation_alone : forall prepared, can_ack prepared false = false.
Proof. intros []; reflexivity. Qed.
Theorem failed_dependencies_cannot_ack : forall final_result, can_ack false final_result = false.
Proof. reflexivity. Qed.
Print Assumptions one_data_only_ticket.
Print Assumptions no_reply_on_preparation_alone.
Print Assumptions failed_dependencies_cannot_ack.

Definition hosted_data_ack (prepared root scope : bool) := prepared && root && scope.
Theorem selected_root_does_not_replace_scoped_sync : forall prepared,
  hosted_data_ack prepared true false = false.
Proof. intros []; reflexivity. Qed.
Print Assumptions selected_root_does_not_replace_scoped_sync.
