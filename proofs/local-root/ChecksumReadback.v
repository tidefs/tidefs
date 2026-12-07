(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* Each result belongs to one exact record in the already durable readback.
   Worker completion order is not record order. The collector restores
   input order; bounded waves must retain the first error and cannot expose
   a partially verified index. Bytes and all checks are parameters here. *)
Section OrderedReadback.
  Context {Record Error : Type}.
  Variable verify : Record -> option Error.

  Fixpoint first_error (ordered : list (option Error)) : option Error :=
    match ordered with
    | [] => None
    | Some e :: _ => Some e
    | None :: rest => first_error rest
    end.

  Definition first_of (a b : option Error) :=
    match a with Some _ => a | None => b end.

  Lemma first_error_app left right :
    first_error (left ++ right) = first_of (first_error left) (first_error right).
  Proof. induction left as [|[e|] tail IH]; simpl; auto. Qed.

  Theorem bounded_waves_match_serial (waves : list (list Record)) :
    first_error (map verify (concat waves)) =
    fold_right (fun wave later => first_of (first_error (map verify wave)) later)
      None waves.
  Proof. induction waves as [|wave tail IH]; simpl; auto.
    now rewrite map_app, first_error_app, IH.
  Qed.

  Theorem verified_index_has_no_failed_record records :
    first_error (map verify records) = None -> Forall (fun r => verify r = None) records.
  Proof.
    induction records as [|r tail IH]; simpl; intros clean; [constructor|].
    destruct (verify r) as [e|] eqn:verified; [discriminate|].
    now constructor; auto.
  Qed.
End OrderedReadback.
