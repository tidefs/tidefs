(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Strings.String.
Require Import DescriptorRepair.
(* Single and split are decided by the full-record check, not by comparing
   two displayed generation numbers. A split anywhere blocks both repairs. *)
Inductive change := Keep | Add | Block.
Definition apply_with {A} (keep add block : A) c :=
  match c with Keep => keep | Add => add | Block => block end.
Section Plan.
Context {R : Type}.
Definition effect (p : @pair R) := match p with
  | Single _ => Add | Split _ _ => Block | _ => Keep end.
Definition step (p : @pair R) (n : option nat) :=
  apply_with n (option_map S n) None (effect p).
Definition plan p q := step q (step p (Some 0)).
Definition singles (p : @pair R) := match p with Single _ => 1 | _ => 0 end.
Theorem report_blocks_iff p q : plan p q = None <-> run p q = None.
Proof. destruct p,q; cbn; intuition congruence. Qed.
Theorem report_count_exact p q n : plan p q = Some n <->
  (exists x y, run p q = Some (x,y)) /\ n = singles p + singles q.
Proof. destruct p,q; cbn; split; intros H; try discriminate;
  try (inversion H; subst; split; [eexists; eexists; reflexivity|reflexivity]);
  destruct H as [[x [y H]] ->]; congruence. Qed.
Theorem repaired_status p q x y : run p q = Some (x,y) -> plan x y = Some 0.
Proof. destruct p,q;cbn;intro H;inversion H;reflexivity. Qed.
End Plan.
Local Open Scope string_scope.
Definition render c := apply_with "count" "count.map(|n| n + 1)" "None" c.
Definition code := "match self { Self::Unused => " ++ render (effect (@Empty unit)) ++
 ", Self::Single(_) => " ++ render (effect (Single tt)) ++
 ", Self::Mirror(_) => " ++ render (effect (Mirror tt)) ++
 ", Self::Rotation(_, _) => " ++ render (effect (Split tt tt)) ++ " }".
Set Printing Width 1000.
Redirect "repair-status" Eval vm_compute in code.
