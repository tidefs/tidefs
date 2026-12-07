
(** val negb : bool -> bool **)

let negb = function
| true -> false
| false -> true

(** val fst : ('a1 * 'a2) -> 'a1 **)

let fst = function
| (x, _) -> x

(** val snd : ('a1 * 'a2) -> 'a2 **)

let snd = function
| (_, y) -> y

(** val length : 'a1 list -> int **)

let rec length = function
| [] -> 0
| _ :: l' -> Stdlib.Int.succ (length l')

(** val app : 'a1 list -> 'a1 list -> 'a1 list **)

let rec app l m =
  match l with
  | [] -> m
  | a :: l1 -> a :: (app l1 m)

(** val add : int -> int -> int **)

let rec add = (+)

module Nat =
 struct
 end

(** val map : ('a1 -> 'a2) -> 'a1 list -> 'a2 list **)

let rec map f = function
| [] -> []
| a :: l0 -> (f a) :: (map f l0)

(** val seq : int -> int -> int list **)

let rec seq start len =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> [])
    (fun len0 -> start :: (seq (Stdlib.Int.succ start) len0))
    len

(** val in_dec : ('a1 -> 'a1 -> bool) -> 'a1 -> 'a1 list -> bool **)

let rec in_dec h a = function
| [] -> false
| a0 :: l0 -> let s = h a0 a in if s then true else in_dec h a l0

(** val nth_error : 'a1 list -> int -> 'a1 option **)

let rec nth_error l n =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> match l with
              | [] -> None
              | x :: _ -> Some x)
    (fun n0 -> match l with
               | [] -> None
               | _ :: l' -> nth_error l' n0)
    n

(** val count_occ : ('a1 -> 'a1 -> bool) -> 'a1 list -> 'a1 -> int **)

let rec count_occ eq_dec l x =
  match l with
  | [] -> 0
  | y :: tl ->
    let n = count_occ eq_dec tl x in
    if eq_dec y x then Stdlib.Int.succ n else n

(** val forallb : ('a1 -> bool) -> 'a1 list -> bool **)

let rec forallb f = function
| [] -> true
| a :: l0 -> (&&) (f a) (forallb f l0)

(** val nodup : ('a1 -> 'a1 -> bool) -> 'a1 list -> 'a1 list **)

let rec nodup decA = function
| [] -> []
| x :: xs -> if in_dec decA x xs then nodup decA xs else x :: (nodup decA xs)

(** val same_jobs : ('a1 -> 'a1 -> bool) -> 'a1 list -> 'a1 list -> bool **)

let same_jobs dec xs ys =
  forallb (fun a -> (=) (count_occ dec xs a) (count_occ dec ys a)) (app xs ys)

type outcome =
| Exited of int
| Signaled of int

(** val success : (int * outcome) -> bool **)

let success w =
  match snd w with
  | Exited code -> (=) code 0
  | Signaled _ -> false

type worker = { slot : int; pid : int; root : int; named : int; other : int }

(** val row : (int * bool) list **)

let row =
  ((Stdlib.Int.succ 0), false) :: (((Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ 0)))))))))))))))))))),
    false) :: (((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0)))), true) :: []))

(** val ok_worker :
    int -> bool -> int list -> int option list -> worker -> bool **)

let ok_worker limit restricted ids roots w =
  match nth_error ids w.slot with
  | Some p ->
    (match nth_error roots w.slot with
     | Some o ->
       (match o with
        | Some r ->
          (&&)
            ((&&) ((&&) ((=) w.pid p) ((=) w.root r))
              ((=) (add w.named w.other) limit))
            ((||) (negb restricted) ((=) w.other 0))
        | None -> false)
     | None -> false)
  | None -> false

(** val unique : int list -> bool **)

let unique xs =
  (=) (length (nodup (=) xs)) (length xs)

(** val accepts :
    int -> int -> bool -> int list -> int option list -> worker list ->
    (int * outcome) list -> bool **)

let accepts n limit restricted ids roots ws joins =
  (&&)
    ((&&)
      ((&&)
        ((&&)
          ((&&)
            ((&&) ((&&) ((=) (length ids) n) ((=) (length roots) n))
              (unique ids))
            (unique (map (fun w -> w.root) ws)))
          (same_jobs (=) (map (fun w -> w.slot) ws) (seq 0 n)))
        (same_jobs (=) (map fst joins) ids))
      (forallb success joins))
    (forallb (ok_worker limit restricted ids roots) ws)
