(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Strings.String.
Import ListNotations.
(* A pin is keyed by its handle serial. Multiple serials may hold the same
   full placement. Namespace names and equality of payload bytes do not enter
   this update. Failure of finish does not authorize advancing any serial. *)
Inductive action := Finish | Advance.
Definition schedule := [Finish; Advance].
Inductive update := Keep | Replace.
Definition select_update (matches:bool) := if matches then Replace else Keep.
Section Pins.
Context {Serial Placement:Type}.
Variable same_serial:forall a b:Serial,{a=b}+{a<>b}.
Variable same_place:forall a b:Placement,{a=b}+{a<>b}.
Variables old fresh:Placement.
Definition move p := match select_update (if same_place p old then true else false) with
 | Keep=>p | Replace=>fresh end.
Definition rows := list (Serial*Placement).
Fixpoint observe (ps:rows) h := match ps with []=>None | (k,p)::rest=>
  if same_serial h k then Some p else observe rest h end.
Definition advance (ps:rows) : rows := map (fun '(k,p)=>(k,move p)) ps.
Fixpoint run accepted (ps:rows) steps := match steps with []=>ps
 | Finish::rest=>if accepted:bool then run accepted ps rest else ps
 | Advance::rest=>run accepted (advance ps) rest end.
Theorem refused_preserves_pins ps : run false ps schedule=ps.
Proof. reflexivity. Qed.
Theorem each_serial_exact ps h : observe (run true ps schedule) h=option_map move (observe ps h).
Proof. change (observe (advance ps) h = option_map move (observe ps h)). induction ps as [|[k p] rest IH]; simpl;auto.
  destruct (same_serial h k);auto. Qed.
Theorem matching_serial_follows ps h : observe ps h=Some old -> observe (run true ps schedule) h=Some fresh.
Proof. intros E; rewrite each_serial_exact,E; cbn;unfold move;destruct (same_place old old); simpl; congruence. Qed.
Theorem other_serial_stays ps h p : observe ps h=Some p -> p<>old -> observe (run true ps schedule) h=Some p.
Proof. intros E N; rewrite each_serial_exact,E; cbn;unfold move;destruct (same_place p old); simpl; congruence. Qed.
End Pins.
Local Open Scope string_scope.
Definition emit_update u := match u with Keep=>"" | Replace=>"*pin = p;" end.
Definition on_match := emit_update (select_update true).
Definition otherwise := match select_update false with Keep=>"" | Replace=>" else { *pin = p; }" end.
Definition rust a := match a with Finish=>"let stamp = self.finish_fs(id, edit)?;" | Advance=>"for pin in self.handles.pins.values_mut() {
        if *pin == old { " ++ on_match ++ " }" ++ otherwise ++ "
    }" end.
Definition emit := "{
    " ++ String.concat "
    " (map rust schedule) ++ "
    Ok(stamp)
}".
Set Printing Width 2000.
Redirect "pin-advance" Eval vm_compute in emit.
