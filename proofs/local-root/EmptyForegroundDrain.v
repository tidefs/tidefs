From Stdlib Require Import List Bool.
Import ListNotations.

(* Queue persistence is unchanged. The ordinary drain only sees the chosen
   candidate batch; metadata entries belong to raw checkpoint retirement. *)
Section Drain.
  Context {K : Type}.
  Variable ordinary : K -> bool.
  Variable not_protected : K -> bool.
  Variable apply_deletions : list K -> list K -> list K.
  Hypothesis no_candidates : forall queue, apply_deletions queue [] = queue.
  Definition candidates limit queue := firstn limit (filter ordinary queue).
  Definition complete_drain queue batch := apply_deletions queue (filter not_protected batch).
  Theorem empty_batch_omits_protection_without_mutation queue limit :
    candidates limit queue = [] -> complete_drain queue (candidates limit queue) = queue.
  Proof. intro empty; unfold complete_drain; rewrite empty; cbn; apply no_candidates. Qed.
  Theorem nonempty_batch_keeps_exact_protection queue limit :
    candidates limit queue <> [] ->
    (match candidates limit queue with
      | [] => queue
      | batch => complete_drain queue batch
     end) = complete_drain queue (candidates limit queue).
  Proof. destruct (candidates limit queue); [contradiction | reflexivity]. Qed.
End Drain.
Print Assumptions empty_batch_omits_protection_without_mutation.
Print Assumptions nonempty_batch_keeps_exact_protection.
