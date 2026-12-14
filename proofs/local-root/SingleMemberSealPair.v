(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith.
Import ListNotations.

(* One Pool, two disjoint accepted immutable leaf keys, one manifest per
   file. A receipt here denotes the exact current key/birth/checksum, not
   just an opaque acknowledgement. The Pool's strict seal is abstract;
   sector tears and selector recovery are outside this model. *)
Record receipt := Row { key : nat; birth : nat; checksum : nat }.
Definition same (a b : receipt) :=
  (key a =? key b) && (birth a =? birth b) && (checksum a =? checksum b).
Definition matches (expected supplied : receipt * receipt) :=
  same (fst expected) (fst supplied) && same (snd expected) (snd supplied).

Lemma same_exact a b : same a b = true -> a = b.
Proof.
  destruct a, b. unfold same. simpl.
  rewrite !andb_true_iff, !Nat.eqb_eq. intros [[-> ->] ->]. reflexivity.
Qed.

Theorem no_crossed_leaf a b : key a <> key b -> matches (a,b) (b,a) = false.
Proof.
  intros H. destruct (matches (a,b) (b,a)) eqn:E; [|reflexivity].
  apply andb_true_iff in E as [E _]. simpl in E.
  apply same_exact in E. subst. contradiction.
Qed.

Inductive stage := Waiting | Admitted | Sealed | FirstInstalled | BothInstalled | Fenced | Selected.
Inductive event := Admit | Readback (rows : receipt * receipt) | InstallFirst | InstallSecond | Select | Fail | Close.

Definition step (expected : receipt * receipt) (s : stage) (e : event) : stage :=
  match s, e with
  | Waiting, Admit => Admitted
  | Admitted, Readback rows => if matches expected rows then Sealed else Fenced
  | Sealed, InstallFirst => FirstInstalled
  | FirstInstalled, InstallSecond => BothInstalled
  | BothInstalled, Select => Selected
  | Admitted, Fail | Sealed, Fail | FirstInstalled, Fail | BothInstalled, Fail => Fenced
  | _, _ => s
  end.
Definition run expected s es := fold_left (step expected) es s.

Lemma installation_gate expected s e :
  s <> Selected -> step expected s e = Selected -> s = BothInstalled /\ e = Select.
Proof.
  destruct s, e; cbn; try congruence; try (intros; split; reflexivity).
  destruct (matches expected rows); discriminate.
Qed.

Theorem select_needs_explicit_select expected s es :
  s <> Selected -> Forall (fun e => e <> Select) es -> run expected s es <> Selected.
Proof.
  unfold run. intros Hs He. revert s Hs.
  induction He as [|e es He Hes IH]; intros s Hs; simpl; auto.
  apply IH. intros E. apply installation_gate in E; intuition.
Qed.

Lemma fenced_stays_fenced expected es : run expected Fenced es = Fenced.
Proof. induction es as [|e es IH]; [reflexivity|]. destruct e; exact IH. Qed.

Theorem failed_readback_preserves_old_root expected supplied es :
  matches expected supplied = false ->
  run expected Waiting ([Admit; Readback supplied] ++ es) = Fenced.
Proof. intros H. unfold run. simpl. rewrite H. apply fenced_stays_fenced. Qed.

Theorem first_install_failure_preserves_old_root expected supplied es :
  matches expected supplied = true ->
  run expected Waiting ([Admit; Readback supplied; InstallFirst; Fail] ++ es) = Fenced.
Proof. intros H. unfold run. simpl. rewrite H. apply fenced_stays_fenced. Qed.

Theorem verified_pair_selects expected supplied :
  matches expected supplied = true ->
  run expected Waiting [Admit; Readback supplied; InstallFirst; InstallSecond; Select] = Selected.
Proof. intros H. unfold run. simpl. rewrite H. reflexivity. Qed.

Print Assumptions no_crossed_leaf.
Print Assumptions select_needs_explicit_select.
Print Assumptions failed_readback_preserves_old_root.
Print Assumptions first_install_failure_preserves_old_root.
Print Assumptions verified_pair_selects.
