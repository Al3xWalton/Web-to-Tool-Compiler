//! Stamps the build with its git commit, for `--version` and `update`.

fn main() {
    w2t_kit::build::stamp();
}
