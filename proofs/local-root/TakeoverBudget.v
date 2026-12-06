(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import PeanoNat Bool Lia List.
(* All inputs are from one locked, verified member. The free-space scan
   supplies next; this calculation does not prove which bytes the OS read. *)
Definition overhead width first next := if first=?next then 0 else width.
Definition sub x y:=if y<=?x then Some(x-y) else None.
Definition budget width first next stop := if (first<=?next)&&(next<=?stop) then
 Some(next-first, sub (stop-next) (overhead width first next)) else None.
Lemma budget_ok width first next stop : first<=next<=stop -> budget width first next stop=
 Some(next-first,sub (stop-next) (overhead width first next)).
Proof. intro G;unfold budget;rewrite (proj2 (Nat.leb_le _ _) (proj1 G)),(proj2 (Nat.leb_le _ _) (proj2 G));reflexivity. Qed.
Lemma budget_invalid width first next stop : budget width first next stop=None <-> next<first \/ stop<next.
Proof. unfold budget;destruct(Nat.leb_spec first next), (Nat.leb_spec next stop);cbn;intuition (lia || discriminate). Qed.
Definition available width bytes := option_map (fun n=>n/width) bytes.
Definition fits frames (slots:option nat):= match slots with None=>false|Some n=>frames<=?n end.
Lemma fits_exact width first next stop frames : 0<width -> first<=next<=stop ->
 fits frames (available width (sub (stop-next) (overhead width first next)))=true <->
 next+overhead width first next+frames*width<=stop.
Proof. intros W G;unfold sub,available,fits;destruct(Nat.leb_spec (overhead width first next) (stop-next));cbn [option_map];
 [rewrite Nat.leb_le;split;[intro F;pose proof(Nat.mul_le_mono_r _ _ width F);pose proof(Nat.div_mod (stop-next-overhead width first next) width ltac:(lia));nia|intro B;apply Nat.div_le_lower_bound;nia]|intuition (nia || discriminate)]. Qed.
Definition need (frames:nat):=if frames=?0 then 1 else 2.
Definition generation max g frames:=if g+need frames<=?max then Some(S g) else None.
Lemma generation_exact max g frames h : generation max g frames=Some h <-> h=S g /\ h<=max /\ (frames<>0 -> S h<=max).
Proof. unfold generation,need;destruct(Nat.eqb_spec frames 0) as [->|N];[destruct(Nat.leb_spec (g+1) max)|destruct(Nat.leb_spec (g+2) max)];split;intro E;try discriminate;try (injection E as <-;intuition lia);destruct E as [-> [A B]];try reflexivity;try lia;specialize(B N);lia. Qed.

(* The model reserves generations but returns the FIRST generation for
   takeover. Reserving the mutation must not advance the stamp twice. *)
Definition checked max x n := if x+n<=?max then Some(x+n) else None.
Definition clock {A:Type} (add:A->A->option A) g required one :=
 match add g required with None=>None|Some _=>add g one end.
Lemma clock_exact max g frames : clock (checked max) g (need frames) 1=generation max g frames.
Proof. unfold clock,checked,generation;destruct(Nat.leb_spec (g+need frames) max);[|reflexivity].
 rewrite (proj2 (Nat.leb_le (g+1) max) ltac:(unfold need in *;destruct(frames=?0);lia));f_equal;lia. Qed.

(* First reject an invalid cursor. Pay for a replacement allocator only when
   the abandoned-write scan actually advanced that cursor. *)
Definition room width first next stop frames := match budget width first next stop with
 | Some (_,post) => fits frames (available width post) | None => false end.
Theorem room_exact width first next stop frames : 0<width -> room width first next stop frames=true <->
 first<=next<=stop /\ next + overhead width first next + frames*width<=stop.
Proof. intro W;unfold room;destruct (budget width first next stop) as [[a post]|] eqn:B.
 - assert (G:first<=next<=stop) by (destruct (Nat.le_gt_cases first next),(Nat.le_gt_cases next stop);try lia;
    exfalso;assert (budget width first next stop=None) by (apply budget_invalid;lia);congruence).
   rewrite (budget_ok _ _ _ _ G) in B;inversion B;subst. rewrite fits_exact by assumption;tauto.
 - apply budget_invalid in B;intuition (lia || discriminate). Qed.
(* The same expression is interpreted on natural numbers and printed for Rust.
   Use checked subtraction and divide available bytes rather than multiplying
   an unchecked caller-provided frame count by the frame size. *)
Definition space_program {V B O:Type}
 (both:B->B->B) (le eq:V->V->B) (choose:B->V->V->V) (subtract:V->V->O)
 (then_sub:O->V->O) (has_frames:O->V->B) (first next stop width zero frames:V) :=
 both (le first next) (has_frames (then_sub (subtract stop next) (choose (eq first next) zero width)) frames).
Lemma space_program_exact w first next stop frames :
 space_program andb Nat.leb Nat.eqb (fun b t f=>if b then t else f) sub
 (fun o n=>match o with Some v=>sub v n|None=>None end)
 (fun o n=>fits n (available w o)) first next stop w 0 frames = room w first next stop frames.
Proof. unfold space_program, room,budget,overhead,sub;destruct(first<=?next),(next<=?stop);reflexivity. Qed.
From Stdlib Require Import Strings.String.
Local Open Scope string_scope.
Definition clock_program {V O:Type} (bind:O->O->O) (add:V->V->O) g required one := bind (add g required) (add g one).
Lemma clock_program_exact max g frames : clock_program (fun o r=>match o with Some _=>r|None=>None end)
 (checked max) g (need frames) 1=generation max g frames.
Proof. apply clock_exact. Qed.
Definition clock_code := clock_program (fun a b=>"{ "++a++"?; "++b++" }")
 (fun x n=>x++".checked_add("++n++")") "g" "if frames == 0 { 1 } else { 2 }" "1".
Definition room_code := space_program (fun a b=>a++" && "++b) (fun a b=>a++" <= "++b)
 (fun a b=>a++" == "++b) (fun b t f=>"if "++b++" { "++t++" } else { "++f++" }")
 (fun x y=>x++".checked_sub("++y++")") (fun o n=>o++".and_then(|bytes| bytes.checked_sub("++n++"))")
 (fun o n=>o++".is_some_and(|bytes| "++n++" <= bytes / BLOCK)") "first" "next" "end" "BLOCK" "0" "frames".
Set Printing Width 1000.
Redirect "takeover-generation" Eval vm_compute in clock_code.
Redirect "takeover-fits" Eval vm_compute in room_code.
