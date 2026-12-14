(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Lia Bool.
Import ListNotations.
(* Ends of verified mapped extents in increasing order. A hole contributes no end. *)
Theorem last_sufficient (ends:list nat) last capacity :
 In last ends -> Forall (fun e=>e<=last) ends ->
 (last<=capacity <-> Forall (fun e=>e<=capacity) ends).
Proof. rewrite !Forall_forall;intros I H;split;intros; eauto using Nat.le_trans. Qed.
Inductive action := Same | Protected | Extend | Catalog.
Definition branch {A}(cond:bool->A->A->A)(same cut grow:bool)(s p e c:A) :=
 cond same s (cond cut p (cond grow e c)).
Definition plan same cut grow := branch (fun b x y=>if b then x else y) same cut grow Same Protected Extend Catalog.
Definition frames a:= match a with Same|Protected=>0 | Extend=>4 | Catalog=>2 end.
Theorem noop_no_mutation cut grow : plan true cut grow=Same /\ frames(plan true cut grow)=0.
Proof. auto. Qed.
Theorem protected_no_mutation grow : plan false true grow=Protected /\ frames(plan false true grow)=0.
Proof. auto. Qed.
Theorem changed_budget grow : frames(plan false false grow)=2 + (if grow then 2 else 0).
Proof. now destruct grow. Qed.
Definition pad {A}(zero:A) (bytes:list A) n := bytes++repeat zero (n-length bytes).
Theorem growth_preserves {A} (zero:A) (bytes:list A) n : length bytes<=n ->
 length (pad zero bytes n)=n /\ firstn (length bytes) (pad zero bytes n)=bytes /\
 skipn (length bytes) (pad zero bytes n)=repeat zero (n-length bytes).
Proof. intro H;unfold pad;rewrite app_length,repeat_length,firstn_app,skipn_app,firstn_all,skipn_all,Nat.sub_diag;cbn;rewrite app_nil_r;intuition lia. Qed.
From Stdlib Require Import Strings.String.
Local Open Scope string_scope.
Definition arm a := match a with Same=>"Action::Same"|Protected=>"Action::Protected"|Extend=>"Action::Extend"|Catalog=>"Action::Catalog" end.
Definition render := "match (same, cut, grow) {
    (true, _, _) => " ++arm (plan true false false)++ ",
    (false, true, _) => " ++arm (plan false true false)++ ",
    (false, false, true) => " ++arm (plan false false true)++ ",
    (false, false, false) => " ++arm (plan false false false)++ ",
}".
Redirect "volume-resize" Eval vm_compute in render.

(* An observed no-op and a published resize both return a verified root.
   A failed output sink does not change that verification or the capacity. *)
Definition deliver_verified_resize {root : Type} (selected : root) (capacity : nat)
    (written flushed : bool) :=
  if andb written flushed then (true, None) else (false, Some (selected, capacity)).

Theorem failed_canonical_resize_receipt_keeps_verified_root {root : Type}
    (selected : root) capacity written flushed :
  written = false \/ flushed = false ->
  deliver_verified_resize selected capacity written flushed =
    (false, Some (selected, capacity)).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions failed_canonical_resize_receipt_keeps_verified_root.

(* Given a verified live row, a plan can be Same, a budgeted change, or a
   protected tail. Observe requires no writable catalog, Change does. *)
Inductive admission := Observe | DenyRetired | Change | RefusePlan.
Definition admit a (mixed:bool) := match a with
 | Same=>Observe | _=>if mixed then DenyRetired else
   match a with Protected=>RefusePlan | _=>Change end end.
Theorem observe_exact a m : admit a m=Observe <-> a=Same.
Proof. destruct a,m;cbn;intuition congruence. Qed.
Theorem mixed_no_writer a : admit a true<>Change.
Proof. destruct a;discriminate. Qed.
Theorem change_requires_clean a m : admit a m=Change <->
 (a=Extend \/ a=Catalog) /\ m=false.
Proof. destruct a,m;cbn;intuition congruence. Qed.
Definition branch_code d := match d with
 | Observe=>"return Ok(view.stamp())" | DenyRetired=>"return Err(record.refusal(DatasetId(*id)))"
 | Change=>"change" | RefusePlan=>"return Err(e)" end.
Definition render_admission := "match (plan, retired.first_key_value()) {
    (Ok(None), _) => " ++ branch_code (admit Same false) ++ ",
    (_, Some((id, record))) => " ++ branch_code (admit Catalog true) ++ ",
    (Ok(Some(change)), None) => " ++ branch_code (admit Extend false) ++ ",
    (Err(e), None) => " ++ branch_code (admit Protected false) ++ ",
}".
Redirect "resize-admission" Eval vm_compute in render_admission.
