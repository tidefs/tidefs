From Stdlib Require Import Arith Bool.

(* The carrier has already authenticated and applied the exact data edit
   using checked arithmetic. This model separates new-work admission from
   accounting for that edit. It does not prove allocation or receipt I/O. *)
Definition account (exact : option nat) (physical : nat) (quota : option nat) :=
  match exact with
  | None => None
  | Some bytes =>
      if (bytes <=? physical) &&
         match quota with None => true | Some limit => bytes <=? limit end
      then Some bytes else None
  end.

Definition recover (exact : option nat) (physical : nat) (authenticated : bool) :=
  if authenticated then account exact physical None else None.

Theorem authenticated_replay_records_exact_usage : forall bytes physical,
  bytes <= physical -> recover (Some bytes) physical true = Some bytes.
Proof. intros. unfold recover, account. apply Nat.leb_le in H. now rewrite H. Qed.

Theorem replay_keeps_validation : forall exact bytes physical,
  recover exact physical false = None /\
  recover None physical true = None /\
  (physical < bytes -> recover (Some bytes) physical true = None).
Proof. intros. repeat split. intros H. unfold recover, account.
  apply Nat.leb_gt in H. now rewrite H. Qed.

Theorem new_work_still_refuses_over_quota : forall bytes physical quota,
  quota < bytes -> account (Some bytes) physical (Some quota) = None.
Proof. intros. unfold account. apply Nat.leb_gt in H. now rewrite H, andb_false_r. Qed.

Print Assumptions authenticated_replay_records_exact_usage.
Print Assumptions replay_keeps_validation.
Print Assumptions new_work_still_refuses_over_quota.
